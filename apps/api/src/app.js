import express from "express";
import { rateLimit } from "express-rate-limit";
import mongoose from "mongoose";
import { randomBytes } from "node:crypto";
import { z } from "zod";
import { Audit, Broadcast, Business, User, Login, Pairing } from "./models.js";
import { installBroadcastRoutes } from "./broadcast.js";
import { installPairingRoutes } from "./pairing.js";
import { isLegacyBusiness, readLegacyAudit, readLegacyBusinesses } from "./legacy-business.js";
import { token, hash, passwordHash, passwordMatches, limitsAllow, liveLeases } from "./security.js";

const fail = (status, message) => Object.assign(new Error(message), { status });
const idSchema = z.string().regex(/^[a-f0-9]{24}$/);
const identity = {
  name: z.string().trim().min(1).max(100),
  email: z.email().max(254).transform(email => email.toLowerCase()),
  password: z.string().min(12).max(128)
};
const limitsSchema = z.object({
  viewers: z.number().int().min(1).max(10000),
  devices: z.number().int().min(1).max(10000),
  sessions: z.number().int().min(1).max(1000)
}).strict();
const expirySchema = z.iso.datetime().transform(value => new Date(value)).refine(value => value > new Date(), "Expiry must be in the future");
const publicUser = user => ({
  id: String(user._id), name: user.name, email: user.email, role: user.role,
  business: user.business && String(user.business), viewerId: user.viewerId, enabled: user.enabled
});
const publicBusiness = business => ({
  id: String(business._id), name: business.name || business.businessName, enabled: business.enabled,
  expiresAt: business.expiresAt, limits: business.limits, viewerCount: business.viewerCount,
  devices: (business.devices ?? []).map(device => ({ id: String(device._id), name: device.name })),
  activeSessions: liveLeases(business.leases ?? []).length
});
const publicSessions = business => liveLeases(business.leases ?? []).map(lease => ({
  id: String(lease._id), viewer: String(lease.viewer), status: lease.status, expiresAt: lease.expiresAt
}));
const audit = (request, business, action, target, session) => Audit.create([{
  actor: request.user._id, business, action, target: String(target)
}], { session });

export function createApp({ origin = "http://127.0.0.1:5173", secure = false, trustProxy = false, pairingKey, ice } = {}) {
  const app = express();
  app.disable("x-powered-by");
  app.set("trust proxy", trustProxy);
  app.get("/healthz", (request, response) => response.status(mongoose.connection.readyState === 1 ? 200 : 503).json({ ready: mongoose.connection.readyState === 1 }));
  app.use(express.json({ limit: "32kb" }));
  app.use("/api", rateLimit({ windowMs: 60_000, limit: 600, standardHeaders: "draft-8", legacyHeaders: false }));
  app.use("/api", (request, response, next) => {
    response.set("Cache-Control", "no-store");
    if (!["GET", "HEAD"].includes(request.method) && request.get("Origin") !== origin) {
      return next(fail(403, "Unexpected request origin"));
    }
    next();
  });
  const cookie = (response, value, age) => response.cookie("guide_session", value, {
    httpOnly: true, secure, sameSite: "strict", path: "/api", maxAge: age
  });
  app.post("/api/login", rateLimit({ windowMs: 900_000, limit: 10 }), async (request, response) => {
    const body = z.object({ email: identity.email, password: z.string().min(1).max(128) }).strict().parse(request.body);
    const user = await User.findOne({ email: body.email, enabled: true }).select("+passwordHash");
    if (!user || !await passwordMatches(body.password, user.passwordHash)) throw fail(401, "Invalid email or password");
    if (request.query.portal === "admin" && user.role === "viewer") throw fail(403, "Viewer accounts sign in through Guide Bot Viewer");
    if (request.query.portal === "broadcast" && user.role !== "viewer") throw fail(403, "Sign in with a Viewer account");
    const value = token();
    await Login.create({ tokenHash: hash(value), user: user._id, expiresAt: new Date(Date.now() + 8 * 3600_000) });
    cookie(response, value, 8 * 3600_000);
    response.json(publicUser(user));
  });
  app.use("/api", async (request, response, next) => {
    const value = request.headers.cookie?.split(";").map(item => item.trim()).find(item => item.startsWith("guide_session="))?.slice(14);
    if (!value || !/^[a-f0-9]{64}$/.test(value)) throw fail(401, "Sign in to continue");
    const login = await Login.findOne({ tokenHash: hash(value), expiresAt: { $gt: new Date() } });
    const user = login && await User.findOne({ _id: login.user, enabled: true });
    if (!user) throw fail(401, "Session expired");
    request.user = user;
    request.login = login;
    next();
  });
  const role = allowed => (request, response, next) => {
    if (!allowed.includes(request.user.role)) return next(fail(403, "Permission denied"));
    next();
  };
  app.get("/api/me", (request, response) => response.json(publicUser(request.user)));
  app.post("/api/logout", async (request, response) => {
    const transaction = await mongoose.startSession();
    try {
      await transaction.withTransaction(async () => {
        const pairings = await Pairing.find({ $or: [{ viewerLogin: request.login._id }, { hostLogin: request.login._id }] }).session(transaction);
        const ids = pairings.map(pairing => pairing._id);
        const broadcasts = await Broadcast.find({ $or: [{ senderLogin: request.login._id }, { receiverLogin: request.login._id }] }).session(transaction);
        ids.push(...broadcasts.map(broadcast => broadcast._id));
        await Business.updateMany({ "leases._id": { $in: ids } }, { $pull: { leases: { _id: { $in: ids } } } }, { session: transaction });
        await Pairing.deleteMany({ _id: { $in: ids } }, { session: transaction });
        await Broadcast.deleteMany({ _id: { $in: ids } }, { session: transaction });
        await Login.deleteOne({ _id: request.login._id }, { session: transaction });
      });
    } finally { await transaction.endSession(); }
    cookie(response, "", 0);
    response.sendStatus(204);
  });
  app.get("/api/businesses", role(["super_admin"]), async (request, response) => {
    const businesses = await Business.find().sort({ createdAt: -1 }).limit(100).lean();
    const legacy = await readLegacyBusinesses(businesses);
    response.json(businesses.map(row => legacy.get(row.businessId)?.business ?? publicBusiness(row)));
  });
  app.get("/api/businesses/:id", role(["super_admin"]), async (request, response) => {
    const business = await Business.findById(idSchema.parse(request.params.id)).lean();
    if (!business) throw fail(404, "Business not found");
    if (isLegacyBusiness(business)) {
      const legacy = (await readLegacyBusinesses([business])).get(business.businessId);
      return response.json({ ...legacy, audit: await readLegacyAudit(business.businessId) });
    }
    const events = await Audit.find({ business: business._id }).sort({ createdAt: -1 }).limit(50);
    response.json({
      business: publicBusiness(business), sessions: publicSessions(business),
      audit: events.map(event => ({
        id: String(event._id), action: event.action, actor: String(event.actor),
        target: event.target, createdAt: event.createdAt
      }))
    });
  });
  app.post("/api/businesses", role(["super_admin"]), async (request, response) => {
    const body = z.object({
      name: identity.name, admin: z.object(identity).strict(),
      limits: limitsSchema, expiresAt: expirySchema
    }).strict().parse(request.body);
    const license = "GB-" + token();
    const encrypted = await passwordHash(body.admin.password);
    const transaction = await mongoose.startSession();
    let business;
    try {
      await transaction.withTransaction(async () => {
        [business] = await Business.create([{
          name: body.name, limits: body.limits, expiresAt: body.expiresAt, licenseHash: hash(license)
        }], { session: transaction });
        await User.create([{
          name: body.admin.name, email: body.admin.email, passwordHash: encrypted,
          role: "business_admin", business: business._id
        }], { session: transaction });
        await audit(request, business._id, "Business onboarded", business._id, transaction);
      });
    } finally { await transaction.endSession(); }
    response.status(201).json({ business: publicBusiness(business), license });
  });
  app.patch("/api/businesses/:id", role(["super_admin"]), async (request, response) => {
    const id = idSchema.parse(request.params.id);
    const body = z.object({ limits: limitsSchema, expiresAt: expirySchema, enabled: z.boolean() }).strict().parse(request.body);
    const transaction = await mongoose.startSession();
    let business;
    try {
      await transaction.withTransaction(async () => {
        business = await Business.findOne({ _id: id, name: { $type: "string" } }).session(transaction);
        if (!business) throw fail(404, "Business not found");
        if (body.limits.viewers < business.viewerCount || body.limits.devices < business.devices.length || body.limits.sessions < liveLeases(business.leases).length) {
          throw fail(409, "New limits are below current usage");
        }
        Object.assign(business, body);
        await business.save({ session: transaction });
        await audit(request, business._id, "Subscription updated", business._id, transaction);
      });
    } finally { await transaction.endSession(); }
    response.json(publicBusiness(business));
  });
  app.get("/api/team", role(["business_admin"]), async (request, response) => {
    const business = await Business.findById(request.user.business);
    if (!business) throw fail(404, "Business not found");
    const users = await User.find({ business: business._id, role: "viewer" }).sort({ createdAt: -1 }).limit(1000);
    response.json({ business: publicBusiness(business), users: users.map(publicUser), sessions: publicSessions(business) });
  });
  async function revokeDevice(request, response) {
    const id = idSchema.parse(request.params.id);
    const businessId = request.user.role === "super_admin" ? idSchema.parse(request.params.businessId) : request.user.business;
    const transaction = await mongoose.startSession();
    try {
      await transaction.withTransaction(async () => {
        const business = await Business.findById(businessId).session(transaction);
        const device = business?.devices.id(id);
        if (!device) throw fail(404, "Device not found in your business");
        const pairings = await Pairing.find({ business: business._id, hostDevice: device.key }).session(transaction);
        const ids = new Set(pairings.map(pairing => String(pairing._id)));
        business.leases = business.leases.filter(lease => lease.device !== device.key && !ids.has(String(lease._id)));
        await Pairing.deleteMany({ business: business._id, $or: [{ viewerDevice: device.key }, { hostDevice: device.key }] }, { session: transaction });
        device.deleteOne();
        await business.save({ session: transaction });
        await audit(request, business._id, "Device revoked", id, transaction);
      });
    } finally { await transaction.endSession(); }
    response.sendStatus(204);
  }
  app.delete("/api/devices/:id", role(["business_admin"]), revokeDevice);
  app.delete("/api/businesses/:businessId/devices/:id", role(["super_admin"]), revokeDevice);
  app.post("/api/team", role(["business_admin"]), async (request, response) => {
    const body = z.object(identity).strict().parse(request.body);
    const encrypted = await passwordHash(body.password);
    const transaction = await mongoose.startSession();
    let user;
    try {
      await transaction.withTransaction(async () => {
        const business = await Business.findById(request.user.business).session(transaction);
        if (!business || !limitsAllow(business)) throw fail(403, "Business license expired or disabled");
        if (business.viewerCount >= business.limits.viewers) throw fail(409, "Viewer account limit reached");
        business.viewerCount += 1;
        await business.save({ session: transaction });
        [user] = await User.create([{
          ...body, password: undefined, passwordHash: encrypted, role: "viewer",
          business: business._id, viewerId: "VW-" + randomBytes(4).toString("hex").toUpperCase()
        }], { session: transaction });
        await audit(request, business._id, "Viewer created", user._id, transaction);
      });
    } finally { await transaction.endSession(); }
    response.status(201).json(publicUser(user));
  });
  app.patch("/api/team/:id", role(["business_admin"]), async (request, response) => {
    const id = idSchema.parse(request.params.id);
    const body = z.object({
      name: identity.name.optional(), email: identity.email.optional(),
      enabled: z.boolean().optional(), password: identity.password.optional()
    }).strict().refine(value => Object.keys(value).length > 0, "Specify a change").parse(request.body);
    const { password, ...changes } = body;
    if (password) changes.passwordHash = await passwordHash(password);
    const transaction = await mongoose.startSession();
    let user;
    try {
      await transaction.withTransaction(async () => {
        user = await User.findOneAndUpdate({
          _id: id, business: request.user.business, role: "viewer"
        }, changes, { new: true, session: transaction });
        if (!user) throw fail(404, "Viewer not found");
        if (changes.enabled === false || password) {
          await Login.deleteMany({ user: user._id }, { session: transaction });
          await Business.updateOne({ _id: request.user.business },
            { $pull: { leases: { $or: [{ viewer: user._id }, { operator: user._id }] } } }, { session: transaction });
          await Pairing.deleteMany({ business: request.user.business, $or: [{ viewer: user._id }, { host: user._id }] }, { session: transaction });
        }
        await audit(request, request.user.business, password ? "Viewer password reset" : "Viewer updated", user._id, transaction);
      });
    } finally { await transaction.endSession(); }
    response.json(publicUser(user));
  });
  app.post("/api/viewer/wait", role(["viewer"]), async (request, response) => {
    const body = z.object({ deviceId: z.string().uuid(), deviceName: identity.name }).strict().parse(request.body);
    const transaction = await mongoose.startSession();
    let lease;
    try {
      await transaction.withTransaction(async () => {
        const viewer = await User.findOne({ _id: request.user._id, enabled: true }).session(transaction);
        if (!viewer) throw fail(403, "Viewer account is disabled");
        const business = await Business.findById(request.user.business).session(transaction);
        if (!business || !limitsAllow(business)) throw fail(403, "Business license expired or disabled");
        business.leases = liveLeases(business.leases);
        const deviceKey = hash(String(request.user._id) + ":" + body.deviceId);
        if (!business.devices.some(device => device.key === deviceKey)) {
          if (business.devices.length >= business.limits.devices) throw fail(409, "Device limit reached");
          business.devices.push({ key: deviceKey, viewer: request.user._id, name: body.deviceName });
        }
        const existing = business.leases.find(item => item.kind !== "broadcast" && String(item.viewer) === String(request.user._id) && item.device === deviceKey);
        if (existing) {
          lease = existing;
        } else {
          if (business.leases.length >= business.limits.sessions) throw fail(409, "Concurrent session limit reached");
          business.leases.push({
            viewer: request.user._id, device: deviceKey, status: "waiting",
            expiresAt: new Date(Math.min(Date.now() + 60_000, business.expiresAt.getTime()))
          });
          lease = business.leases.at(-1);
        }
        await business.save({ session: transaction });
      });
    } finally { await transaction.endSession(); }
    response.json({ id: String(lease._id), status: lease.status, expiresAt: lease.expiresAt, viewerId: request.user.viewerId });
  });
  app.get("/api/viewer/sessions/:id", role(["viewer"]), async (request, response) => {
    const id = idSchema.parse(request.params.id);
    const business = await Business.findById(request.user.business);
    const lease = business?.leases.id(id);
    if (!business || !limitsAllow(business) || !lease || lease.kind === "broadcast" || String(lease.viewer) !== String(request.user._id) || lease.expiresAt <= new Date()) {
      throw fail(404, "Session expired");
    }
    response.json({ id, status: lease.status, expiresAt: lease.expiresAt });
  });
  app.post("/api/host/approve", role(["viewer", "business_admin"]), async (request, response) => {
    const { viewerId } = z.object({ viewerId: z.string().regex(/^VW-[A-F0-9]{8}$/) }).strict().parse(request.body);
    const viewer = await User.findOne({ viewerId, business: request.user.business, role: "viewer", enabled: true });
    if (!viewer) throw fail(404, "Viewer not found in your business");
    const business = await Business.findById(request.user.business);
    if (!business || !limitsAllow(business)) throw fail(403, "Business license expired or disabled");
    const waiting = liveLeases(business.leases).filter(lease => lease.kind !== "broadcast" && String(lease.viewer) === String(viewer._id) && lease.status === "waiting");
    if (waiting.length !== 1) throw fail(409, "Viewer must have exactly one waiting device");
    const lease = waiting[0];
    if (await Pairing.exists({ _id: lease._id })) throw fail(409, "Approve this request in the desktop host application");
    const expiresAt = new Date(Math.min(Date.now() + 30 * 60_000, business.expiresAt.getTime()));
    const result = await Business.updateOne({
      _id: business._id, enabled: true, expiresAt: { $gt: new Date() },
      leases: { $elemMatch: { _id: lease._id, status: "waiting", expiresAt: { $gt: new Date() } } }
    }, { $set: {
      "leases.$.status": "approved", "leases.$.operator": request.user._id, "leases.$.expiresAt": expiresAt
    } });
    if (!result.modifiedCount) throw fail(409, "Connection request expired or was already approved");
    response.json({ id: String(lease._id), status: "approved", expiresAt });
  });
  async function revokeSession(request, response) {
    const id = idSchema.parse(request.params.id);
    const businessId = request.user.role === "super_admin" ? idSchema.parse(request.params.businessId) : request.user.business;
    const owner = request.user.role !== "viewer" ? {} : {
      kind: { $ne: "broadcast" },
      $or: [{ viewer: request.user._id }, { operator: request.user._id }]
    };
    const transaction = await mongoose.startSession();
    try {
      await transaction.withTransaction(async () => {
        const result = await Business.updateOne({ _id: businessId },
          { $pull: { leases: { _id: id, ...owner } } }, { session: transaction });
        if (!result.modifiedCount) return;
        await Pairing.deleteOne({ _id: id, business: businessId }, { session: transaction });
        await Broadcast.deleteOne({ _id: id, business: businessId }, { session: transaction });
        await audit(request, businessId, "Session revoked", id, transaction);
      });
    } finally { await transaction.endSession(); }
    response.sendStatus(204);
  }
  app.delete("/api/sessions/:id", role(["viewer", "business_admin"]), revokeSession);
  app.delete("/api/businesses/:businessId/sessions/:id", role(["super_admin"]), revokeSession);
  installPairingRoutes(app, { role, fail, encryptionKey: pairingKey, ice });
  installBroadcastRoutes(app, { role, fail });
  app.use((error, request, response, next) => {
    if (response.headersSent) return next(error);
    if (error instanceof z.ZodError) return response.status(400).json({ error: error.issues[0]?.message || "Invalid request" });
    if (error.code === 11000) {
      if (error.keyPattern?.email) return response.status(409).json({ error: "This email is already registered. Use a different email address.", field: "email" });
      if (error.keyPattern?.viewerId) return response.status(409).json({ error: "Could not assign a unique Viewer ID. Try again." });
      return response.status(409).json({ error: "A record with these details already exists." });
    }
    if (error.name === "VersionError") return response.status(409).json({ error: "Data changed. Refresh and try again." });
    const status = error.status || 500;
    if (status === 500) console.error(error.name, error.message);
    response.status(status).json({ error: status === 500 ? "Request failed" : error.message });
  });
  return app;
}
