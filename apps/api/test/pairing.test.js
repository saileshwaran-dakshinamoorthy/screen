import test from "node:test";
import assert from "node:assert/strict";
import mongoose from "mongoose";
import request from "supertest";
import { MongoMemoryReplSet } from "mongodb-memory-server";
import { createApp } from "../src/app.js";
import { Business, User, Login, Pairing } from "../src/models.js";
import { passwordHash } from "../src/security.js";
import { createHmac } from "node:crypto";

test("desktop pairing binds logins, enforces consent/quotas, encrypts keys and revokes host devices", { timeout: 180_000 }, async () => {
  const replica = await MongoMemoryReplSet.create({ replSet: { count: 1 } });
  try {
    await mongoose.connect(replica.getUri());
    await Promise.all([Business.init(), User.init(), Login.init(), Pairing.init()]);
    const origin = "http://127.0.0.1:5173";
    const turnSecret = "ab".repeat(32);
    const app = createApp({ origin, pairingKey: "a1".repeat(32), ice: { turnServer: "127.0.0.1:3478", turnSecret, realm: "guidebot.test" } });
    const viewer = request.agent(app), host = request.agent(app), stranger = request.agent(app), otherLogin = request.agent(app);
    const business = await Business.create({ name: "Pairing", expiresAt: new Date(Date.now() + 3600_000), limits: { viewers: 2, devices: 2, sessions: 1 }, licenseHash: "test" });
    const second = await Business.create({ name: "Other business", expiresAt: business.expiresAt, limits: business.limits, licenseHash: "other" });
    const password = "desktop-test-password-123";
    const encrypted = await passwordHash(password);
    await User.create([
      { name: "Viewer", email: "viewer@pair.test", passwordHash: encrypted, business: business._id, role: "viewer", viewerId: "VW-11223344" },
      { name: "Host", email: "host@pair.test", passwordHash: encrypted, business: business._id, role: "business_admin" },
      { name: "Other", email: "other@pair.test", passwordHash: encrypted, business: second._id, role: "business_admin" }
    ]);
    const post = (agent, path, body) => agent.post("/api" + path).set("Origin", origin).send(body);
    for (const [agent, email] of [[viewer, "viewer@pair.test"], [host, "host@pair.test"], [stranger, "other@pair.test"], [otherLogin, "viewer@pair.test"]]) await post(agent, "/login", { email, password }).expect(200);
    await request(app).get("/api/desktop/ice").expect(401);
    const ice = await viewer.get("/api/desktop/ice").expect(200);
    assert.equal(ice.body.stunServer, "127.0.0.1:3478");
    assert.equal(ice.body.turn.password, createHmac("sha1", turnSecret).update(ice.body.turn.username).digest("base64"));
    assert.notEqual(ice.body.turn.password, turnSecret);
    assert.ok(Number(ice.body.turn.username.split(":")[0]) * 1000 <= business.expiresAt.getTime());
    const viewerBody = { deviceId: "d9acf56d-a616-4487-90b8-19cb1671de47", deviceName: "Viewer PC", candidates: [{ kind: "host", address: "127.0.0.1:4000" }] };
    await post(viewer, "/desktop/wait", { ...viewerBody, candidates: [{ kind: "host", address: "224.0.0.1:1234" }] }).expect(400);
    const pending = await post(viewer, "/desktop/wait", viewerBody).expect(200);
    const path = "/api/desktop/sessions/" + pending.body.id;
    const waiting = await viewer.get(path).expect(200);
    assert.equal(waiting.body.sessionKey, undefined);
    assert.deepEqual(waiting.body.candidates, []);
    await otherLogin.get(path).expect(404);
    await post(host, "/host/approve", { viewerId: "VW-11223344" }).expect(409);
    await post(viewer, "/desktop/wait", viewerBody).expect(409);
    const hostBody = { deviceId: "0c5eed21-3140-473a-b5cd-650c613753bf", deviceName: "Host PC", viewerId: "VW-11223344", candidates: [{ kind: "host", address: "127.0.0.1:5000" }] };
    await post(stranger, "/desktop/prepare", hostBody).expect(404);
    await post(host, "/desktop/prepare", hostBody).expect(200);
    await post(host, "/desktop/prepare", hostBody).expect(409);
    await post(viewer, "/desktop/sessions/" + pending.body.id + "/approve", { permission: "control" }).expect(409);
    await post(host, "/desktop/sessions/" + pending.body.id + "/approve", { permission: "view_only" }).expect(204);
    const approved = await viewer.get(path).expect(200), hostState = await host.get(path).expect(200);
    assert.equal(approved.body.status, "approved");
    assert.equal(approved.body.permission, "view_only");
    assert.match(approved.body.sessionKey, /^[a-f0-9]{64}$/);
    assert.equal(approved.body.sessionKey, hostState.body.sessionKey);
    assert.equal(approved.body.candidates[0].address, "127.0.0.1:5000");
    assert.equal(hostState.body.candidates[0].address, "127.0.0.1:4000");
    const stored = await Pairing.findById(pending.body.id).select("+sealedKey");
    assert.ok(stored.sealedKey);
    assert.ok(!stored.sealedKey.includes(approved.body.sessionKey));
    await stranger.get(path).expect(404);
    const team = await host.get("/api/team").expect(200);
    const hostDevice = team.body.business.devices.find(device => device.name === "Host PC");
    await host.delete("/api/devices/" + hostDevice.id).set("Origin", origin).expect(204);
    await viewer.get(path).expect(404);
    await host.get(path).expect(404);
    const secondRequest = await post(viewer, "/desktop/wait", viewerBody).expect(200);
    await post(host, "/desktop/prepare", hostBody).expect(200);
    await post(host, "/desktop/sessions/" + secondRequest.body.id + "/approve", { permission: "control" }).expect(204);
    await post(host, "/logout").expect(204);
    await viewer.get("/api/desktop/sessions/" + secondRequest.body.id).expect(404);
    assert.equal((await Business.findById(business._id)).leases.length, 0);
    await Business.updateOne({ _id: business._id }, { enabled: false });
    await viewer.get("/api/desktop/ice").expect(403);
  } finally { await mongoose.disconnect(); await replica.stop(); }
});
