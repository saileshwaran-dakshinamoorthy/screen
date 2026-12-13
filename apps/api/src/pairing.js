import mongoose from "mongoose";
import { createCipheriv, createDecipheriv, createHmac, randomBytes } from "node:crypto";
import { rateLimit } from "express-rate-limit";
import { isIP } from "node:net";
import { z } from "zod";
import { Business, User, Login, Pairing } from "./models.js";
import { hash, limitsAllow, liveLeases } from "./security.js";

const developmentKey = randomBytes(32);
const idSchema = z.string().regex(/^[a-f0-9]{24}$/);
const deviceSchema = {
  deviceId: z.string().uuid(), deviceName: z.string().trim().min(1).max(100)
};
const candidateSchema = z.object({
  kind: z.enum(["host", "server_reflexive", "relay"]),
  address: z.string().max(96).refine(value => {
    const match = /^(?:\[([^\]]+)\]|([^:]+)):(\d{1,5})$/.exec(value);
    if (!match) return false;
    const ip = match[1] || match[2], port = Number(match[3]);
    return isIP(ip) !== 0 && port > 0 && port <= 65535 && ip !== "0.0.0.0" && ip !== "::" && ip !== "255.255.255.255"
      && !(isIP(ip) === 4 && Number(ip.split(".")[0]) >= 224) && !/^ff/i.test(ip);
  }, "Expected a unicast IP address and UDP port")
}).strict();
const candidates = z.array(candidateSchema).min(1).max(8);

export function installPairingRoutes(app, { role, fail, encryptionKey, ice = {} }) {
  const key = encryptionKey ? Buffer.from(encryptionKey, "hex") : developmentKey;
  if (key.length !== 32 || (encryptionKey && !/^[a-f0-9]{64}$/i.test(encryptionKey))) throw new Error("PAIRING_ENCRYPTION_KEY must contain 64 hexadecimal characters");
  const seal = value => {
    const nonce = randomBytes(12), cipher = createCipheriv("aes-256-gcm", key, nonce);
    const encrypted = Buffer.concat([cipher.update(value, "utf8"), cipher.final()]);
    return Buffer.concat([nonce, cipher.getAuthTag(), encrypted]).toString("base64");
  };
  const unseal = value => {
    const bytes = Buffer.from(value, "base64");
    const cipher = createDecipheriv("aes-256-gcm", key, bytes.subarray(0, 12));
    cipher.setAuthTag(bytes.subarray(12, 28));
    return Buffer.concat([cipher.update(bytes.subarray(28)), cipher.final()]).toString("utf8");
  };
  const registerDevice = (business, user, body) => {
    const deviceKey = hash(String(user._id) + ":" + body.deviceId);
    if (!business.devices.some(device => device.key === deviceKey)) {
      if (business.devices.length >= business.limits.devices) throw fail(409, "Device limit reached");
      business.devices.push({ key: deviceKey, viewer: user._id, name: body.deviceName });
    }
    return deviceKey;
  };
  const licensed = business => {
    if (!business || !limitsAllow(business)) throw fail(403, "Business license expired or disabled");
  };
  for (const address of [ice.stunServer, ice.turnServer].filter(Boolean)) candidateSchema.parse({ kind: "host", address });
  if (Boolean(ice.turnServer) !== Boolean(ice.turnSecret) || (ice.turnSecret && !/^[a-f0-9]{64}$/i.test(ice.turnSecret))) throw new Error("Configure TURN_SERVER and a 64-hex-character TURN_SHARED_SECRET together");
  if (ice.realm && !/^[A-Za-z0-9.-]{1,128}$/.test(ice.realm)) throw new Error("Invalid TURN_REALM");
  app.get("/api/desktop/ice", role(["viewer", "business_admin"]), rateLimit({ windowMs: 60_000, limit: 6, keyGenerator: request => String(request.login._id) }), async (request, response) => {
    const business = await Business.findById(request.user.business);
    licensed(business);
    const expires = Math.min(Math.ceil(Date.now() / 300_000) * 300 + 2400, Math.floor(business.expiresAt.getTime() / 1000));
    const username = `${expires}:${request.user._id}`;
    response.json({ stunServer: ice.stunServer || ice.turnServer, turn: ice.turnServer ? {
      server: ice.turnServer, username, password: createHmac("sha1", ice.turnSecret).update(username).digest("base64"), realm: ice.realm || "guidebot"
    } : undefined });
  });
  app.post("/api/desktop/wait", role(["viewer"]), async (request, response) => {
    const body = z.object({ ...deviceSchema, candidates }).strict().parse(request.body);
    const transaction = await mongoose.startSession();
    let id, expiresAt;
    try {
      await transaction.withTransaction(async () => {
        if (!await User.exists({ _id: request.user._id, enabled: true }).session(transaction)) throw fail(403, "Viewer disabled");
        const business = await Business.findById(request.user.business).session(transaction);
        licensed(business);
        business.leases = liveLeases(business.leases);
        const device = registerDevice(business, request.user, body);
        if (business.leases.some(lease => lease.device === device)) throw fail(409, "This device already has a session request");
        if (business.leases.length >= business.limits.sessions) throw fail(409, "Concurrent session limit reached");
        expiresAt = new Date(Math.min(Date.now() + 180_000, business.expiresAt.getTime()));
        business.leases.push({ viewer: request.user._id, device, expiresAt });
        id = business.leases.at(-1)._id;
        await business.save({ session: transaction });
        await Pairing.create([{
          _id: id, business: business._id, viewer: request.user._id, viewerLogin: request.login._id,
          viewerDevice: device, viewerCandidates: body.candidates, expiresAt
        }], { session: transaction });
      });
    } finally { await transaction.endSession(); }
    response.json({ id: String(id), viewerId: request.user.viewerId, status: "waiting", expiresUnixMs: expiresAt.getTime() });
  });
  app.post("/api/desktop/prepare", role(["viewer", "business_admin"]), async (request, response) => {
    const body = z.object({ ...deviceSchema, candidates, viewerId: z.string().regex(/^VW-[A-F0-9]{8}$/) }).strict().parse(request.body);
    const transaction = await mongoose.startSession();
    let selected;
    try {
      await transaction.withTransaction(async () => {
        const business = await Business.findById(request.user.business).session(transaction);
        licensed(business);
        const viewer = await User.findOne({ viewerId: body.viewerId, business: business._id, enabled: true, role: "viewer" }).session(transaction);
        if (!viewer) throw fail(404, "Viewer not found in your business");
        const waiting = liveLeases(business.leases).filter(lease => lease.kind !== "broadcast" && String(lease.viewer) === String(viewer._id) && lease.status === "waiting");
        if (waiting.length !== 1) throw fail(409, "Viewer must have exactly one waiting device");
        selected = await Pairing.findOne({ _id: waiting[0]._id, business: business._id, expiresAt: { $gt: new Date() } }).session(transaction);
        if (!selected || selected.hostLogin) throw fail(409, "A desktop request is required and must be unclaimed");
        const hostDevice = registerDevice(business, request.user, body);
        waiting[0].operator = request.user._id;
        await business.save({ session: transaction });
        Object.assign(selected, { host: request.user._id, hostLogin: request.login._id, hostDevice, hostCandidates: body.candidates });
        await selected.save({ session: transaction });
      });
    } finally { await transaction.endSession(); }
    response.json({ id: String(selected._id), viewerId: body.viewerId, status: "waiting", expiresUnixMs: selected.expiresAt.getTime(), remainingMs: Math.max(0, selected.expiresAt.getTime() - Date.now()) });
  });
  app.post("/api/desktop/sessions/:id/approve", role(["viewer", "business_admin"]), async (request, response) => {
    const id = idSchema.parse(request.params.id);
    const { permission } = z.object({ permission: z.enum(["view_only", "control"]) }).strict().parse(request.body);
    const transaction = await mongoose.startSession();
    try {
      await transaction.withTransaction(async () => {
        const business = await Business.findById(request.user.business).session(transaction);
        licensed(business);
        const lease = business.leases.id(id);
        const pairing = await Pairing.findOne({ _id: id, business: business._id, hostLogin: request.login._id }).session(transaction);
        if (!pairing || !lease || lease.status !== "waiting" || lease.expiresAt <= new Date()) throw fail(409, "Desktop request expired or already approved");
        if (!await Login.exists({ _id: pairing.viewerLogin, expiresAt: { $gt: new Date() } }).session(transaction)
          || !await User.exists({ _id: pairing.viewer, enabled: true }).session(transaction)) throw fail(409, "Viewer is no longer signed in");
        const expiresAt = new Date(Math.min(Date.now() + 30 * 60_000, business.expiresAt.getTime()));
        Object.assign(lease, { status: "approved", expiresAt });
        Object.assign(pairing, { permission, sealedKey: seal(randomBytes(32).toString("hex")), expiresAt });
        await business.save({ session: transaction });
        await pairing.save({ session: transaction });
      });
    } finally { await transaction.endSession(); }
    response.sendStatus(204);
  });
  app.get("/api/desktop/sessions/:id", role(["viewer", "business_admin"]), async (request, response) => {
    const id = idSchema.parse(request.params.id);
    const pairing = await Pairing.findOne({ _id: id, business: request.user.business, expiresAt: { $gt: new Date() },
      $or: [{ viewerLogin: request.login._id }, { hostLogin: request.login._id }]
    }).select("+sealedKey");
    const business = pairing && await Business.findById(request.user.business);
    const lease = business?.leases.id(id);
    if (!pairing || !business || !limitsAllow(business) || !lease || lease.expiresAt <= new Date()) throw fail(404, "Session expired or revoked");
    const viewer = String(pairing.viewerLogin) === String(request.login._id);
    if (pairing.hostLogin && (!await Login.exists({ _id: viewer ? pairing.hostLogin : pairing.viewerLogin, expiresAt: { $gt: new Date() } })
      || !await User.exists({ _id: viewer ? pairing.host : pairing.viewer, enabled: true }))) throw fail(404, "Peer signed out or was disabled");
    const approved = lease.status === "approved" && pairing.permission && pairing.sealedKey;
    response.json({ id, status: approved ? "approved" : "waiting", expiresUnixMs: lease.expiresAt.getTime(), remainingMs: Math.max(0, lease.expiresAt.getTime() - Date.now()),
      permission: approved ? pairing.permission : undefined,
      sessionKey: approved ? unseal(pairing.sealedKey) : undefined,
      candidates: approved ? (viewer ? pairing.hostCandidates : pairing.viewerCandidates).map(({ kind, address }) => ({ kind, address })) : []
    });
  });
}
