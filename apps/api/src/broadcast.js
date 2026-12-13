import mongoose from "mongoose";
import { z } from "zod";
import { Broadcast, Business, Login, User } from "./models.js";
import { hash, limitsAllow, liveLeases } from "./security.js";

const idSchema = z.string().regex(/^[a-f0-9]{24}$/);
const waitSchema = z.object({ deviceId: z.uuid() }).strict();
const approveSchema = z.object({ viewerId: z.string().regex(/^VW-[A-F0-9]{8}$/) }).strict();
const signalSchema = z.object({ sdp: z.string().min(1).max(24_000).startsWith("v=0") }).strict();
const view = (broadcast, side) => ({
  id: String(broadcast._id),
  status: broadcast.receiverLogin ? "approved" : "waiting",
  offer: side === "receiver" ? broadcast.offer : undefined,
  answer: side === "sender" ? broadcast.answer : undefined
});

async function transact(work) {
  const session = await mongoose.startSession();
  try { return await session.withTransaction(() => work(session)); }
  finally { await session.endSession(); }
}

export function installBroadcastRoutes(app, { role, fail }) {
  const viewerOnly = role(["viewer"]);
  async function licensed(request, session) {
    const business = await Business.findById(request.user.business).session(session);
    if (!business || !limitsAllow(business)) throw fail(403, "Business license expired or disabled");
    if (!await Login.exists({ _id: request.login._id, expiresAt: { $gt: new Date() } }).session(session)) {
      throw fail(401, "Session expired");
    }
    return business;
  }

  async function active(request, session) {
    const business = await licensed(request, session);
    const id = idSchema.parse(request.params.id);
    const broadcast = await Broadcast.findOne({
      _id: id, business: business._id, expiresAt: { $gt: new Date() },
      $or: [{ senderLogin: request.login._id }, { receiverLogin: request.login._id }]
    }).session(session);
    const lease = business.leases.id(id);
    if (!broadcast || lease?.kind !== "broadcast" || lease.expiresAt <= new Date()) {
      throw fail(404, "Broadcast expired or was revoked");
    }
    const side = broadcast.senderLogin.equals(request.login._id) ? "sender" : "receiver";
    const peerLogin = side === "sender" ? broadcast.receiverLogin : broadcast.senderLogin;
    if (peerLogin && !await Login.exists({ _id: peerLogin, expiresAt: { $gt: new Date() } }).session(session)) {
      throw fail(404, "The other participant signed out");
    }
    return { broadcast, business, lease, side };
  }

  app.post("/api/broadcast/sender/wait", viewerOnly, async (request, response) => {
    const { deviceId } = waitSchema.parse(request.body);
    const broadcast = await transact(async session => {
      const business = await licensed(request, session);
      if (!request.user.viewerId) throw fail(409, "This account has no Viewer ID");
      business.leases = liveLeases(business.leases);
      if (business.leases.some(lease => lease.kind === "broadcast" && lease.viewer.equals(request.user._id))) {
        throw fail(409, "This Sender already has a broadcast request");
      }
      if (business.leases.length >= business.limits.sessions) throw fail(409, "Concurrent session limit reached");
      const device = hash(String(request.user._id) + ":" + deviceId);
      if (!business.devices.some(row => row.key === device)) {
        if (business.devices.length >= business.limits.devices) throw fail(409, "Device limit reached");
        business.devices.push({ key: device, viewer: request.user._id, name: "Browser Sender" });
      }
      const expiresAt = new Date(Math.min(Date.now() + 180_000, business.expiresAt.getTime()));
      business.leases.push({ kind: "broadcast", viewer: request.user._id, device, expiresAt });
      await business.save({ session });
      const [created] = await Broadcast.create([{
        _id: business.leases.at(-1)._id, business: business._id,
        sender: request.user._id, senderLogin: request.login._id, expiresAt
      }], { session });
      return created;
    });
    response.status(201).json(view(broadcast, "sender"));
  });

  app.post("/api/broadcast/receiver/approve", viewerOnly, async (request, response) => {
    const { viewerId } = approveSchema.parse(request.body);
    const broadcast = await transact(async session => {
      const business = await licensed(request, session);
      const sender = await User.findOne({ viewerId, business: business._id, role: "viewer", enabled: true }).session(session);
      if (!sender || sender._id.equals(request.user._id)) throw fail(404, "Enter another Viewer’s ID from your business");
      const waiting = business.leases.find(lease =>
        lease.kind === "broadcast" && lease.viewer.equals(sender._id) && lease.expiresAt > new Date()
      );
      if (!waiting) throw fail(404, "Sender is not waiting for approval");
      const pending = await Broadcast.findOne({ _id: waiting._id, business: business._id }).session(session);
      if (!pending || !await Login.exists({ _id: pending.senderLogin, expiresAt: { $gt: new Date() } }).session(session)) {
        throw fail(404, "Sender is not waiting for approval");
      }
      if (pending.receiverLogin?.equals(request.login._id)) return pending;
      if (pending.receiverLogin) throw fail(409, "A Receiver already approved this broadcast");
      const expiresAt = new Date(Math.min(Date.now() + 1_800_000, business.expiresAt.getTime()));
      Object.assign(waiting, { status: "approved", operator: request.user._id, expiresAt });
      Object.assign(pending, { receiver: request.user._id, receiverLogin: request.login._id, expiresAt });
      await business.save({ session });
      await pending.save({ session });
      return pending;
    });
    response.json(view(broadcast, "receiver"));
  });

  app.get("/api/broadcast/sessions/:id", viewerOnly, async (request, response) => {
    const { broadcast, side } = await active(request, null);
    response.json(view(broadcast, side));
  });

  for (const [field, publisher] of [["offer", "sender"], ["answer", "receiver"]]) {
    app.put("/api/broadcast/sessions/:id/" + field, viewerOnly, async (request, response) => {
      const { sdp } = signalSchema.parse(request.body);
      await transact(async session => {
        const { broadcast, side } = await active(request, session);
        if (side !== publisher) throw fail(403, "Only the " + publisher + " can submit this signal");
        if (!broadcast.receiverLogin || (field === "answer" && !broadcast.offer)) throw fail(409, "Broadcast is not ready");
        if (broadcast[field] === sdp) return;
        if (broadcast[field]) throw fail(409, "Signal already submitted");
        broadcast[field] = sdp;
        await broadcast.save({ session });
      });
      response.sendStatus(204);
    });
  }

  app.delete("/api/broadcast/sessions/:id", viewerOnly, async (request, response) => {
    const id = idSchema.parse(request.params.id);
    await transact(async session => {
      const broadcast = await Broadcast.findOneAndDelete({
        _id: id, business: request.user.business,
        $or: [{ senderLogin: request.login._id }, { receiverLogin: request.login._id }]
      }).session(session);
      if (broadcast) await Business.updateOne({ _id: broadcast.business },
        { $pull: { leases: { _id: id, kind: "broadcast" } } }, { session });
    });
    response.sendStatus(204);
  });
}
