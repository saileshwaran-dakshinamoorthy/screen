import test from "node:test";
import assert from "node:assert/strict";
import mongoose from "mongoose";
import request from "supertest";
import { MongoMemoryReplSet } from "mongodb-memory-server";
import { createApp } from "../src/app.js";
import { Business, User, Login } from "../src/models.js";
import { passwordHash } from "../src/security.js";

test("business isolation, quota transactions, device reservation and host approval", { timeout: 180_000 }, async () => {
  const replica = await MongoMemoryReplSet.create({ replSet: { count: 1 } });
  try {
    await mongoose.connect(replica.getUri());
    await Promise.all([Business.init(), User.init(), Login.init()]);
    await Business.collection.createIndex({ businessId: 1 }, { unique: true });
    await User.collection.createIndex({ userId: 1 }, { unique: true });
    const origin = "http://127.0.0.1:5173";
    const app = createApp({ origin });
    await request(app).get("/healthz").expect(200, { ready: true });
    const superAdmin = request.agent(app);
    const admin = request.agent(app);
    const outsider = request.agent(app);
    const viewer = request.agent(app);
    const password = "test-password-with-entropy";
    await User.create({ name: "Root", email: "root@test.example", role: "super_admin", passwordHash: await passwordHash(password) });
    const post = (agent, path, body) => agent.post("/api" + path).set("Origin", origin).send(body);
    await post(superAdmin, "/login", { email: "root@test.example", password }).expect(200);
    const business = name => ({
      name, admin: { name: name + " Admin", email: name + "@test.example", password },
      limits: { viewers: 1, devices: 1, sessions: 1 },
      expiresAt: new Date(Date.now() + 3600_000).toISOString()
    });
    const created = await post(superAdmin, "/businesses", business("alpha")).expect(201);
    assert.match(created.body.license, /^GB-[a-f0-9]{64}$/);
    const duplicate = await post(superAdmin, "/businesses", business("alpha")).expect(409);
    assert.equal(duplicate.body.field, "email");
    assert.equal(await Business.countDocuments({ name: "alpha" }), 1);
    const legacyBusiness = await Business.collection.insertOne({
      businessId: "biz_legacy", businessName: "Legacy workspace", status: "ACTIVE", subscriptionId: "sub_legacy"
    });
    const legacyExpiry = new Date(Date.now() + 3600_000);
    const db = mongoose.connection.db;
    await db.collection("subscriptions").insertOne({
      businessId: "biz_legacy", subscriptionId: "sub_legacy", status: "ACTIVE", expiryDate: legacyExpiry,
      maxViewers: 3, maxDevices: 4, maxActiveSessions: 2
    });
    await db.collection("licenses").insertOne({
      businessId: "biz_legacy", subscriptionId: "sub_legacy", status: "ACTIVE", expiresAt: legacyExpiry, licenseKey: "secret"
    });
    await db.collection("devices").insertOne({ businessId: "biz_legacy", deviceId: "dev_legacy", deviceName: "Legacy device", status: "ACTIVE" });
    await db.collection("sessions").insertOne({ businessId: "biz_legacy", sessionId: "ses_legacy", userId: "usr_legacy", status: "ACTIVE", expiresAt: legacyExpiry });
    const listed = await superAdmin.get("/api/businesses").expect(200);
    const legacy = listed.body.find(item => item.name === "Legacy workspace");
    assert.equal(legacy.licenseStatus, "Active");
    assert.equal(legacy.activeSessions, 1);
    assert.deepEqual(legacy.limits, { viewers: 3, devices: 4, sessions: 2 });
    assert.deepEqual(legacy.devices, [{ id: "dev_legacy", name: "Legacy device" }]);
    const legacyDetail = await superAdmin.get("/api/businesses/" + legacyBusiness.insertedId).expect(200);
    assert.equal(legacyDetail.body.sessions[0].id, "ses_legacy");
    assert.ok(!legacyDetail.text.includes("secret"));
    await post(superAdmin, "/businesses", business("beta")).expect(201);
    await post(admin, "/login", { email: "alpha@test.example", password }).expect(200);
    await post(outsider, "/login", { email: "beta@test.example", password }).expect(200);
    const createViewer = email => post(admin, "/team", { name: email, email: email + "@test.example", password });
    const results = await Promise.all([createViewer("viewer1"), createViewer("viewer2")]);
    assert.deepEqual(results.map(result => result.status).sort(), [201, 409]);
    const account = results.find(result => result.status === 201).body;
    assert.match(account.viewerId, /^VW-[A-F0-9]{8}$/);
    const patchViewer = (agent, body) => agent.patch("/api/team/" + account.id).set("Origin", origin).send(body);
    const profile = { name: "Updated Viewer", email: "updated@test.example" };
    await patchViewer(outsider, profile).expect(404);
    await patchViewer(admin, { ...profile, business: created.body.business.id }).expect(400);
    const updated = await patchViewer(admin, profile).expect(200);
    assert.equal(updated.body.viewerId, account.viewerId);
    const rejected = await post(viewer, "/login?portal=admin", { email: profile.email, password }).expect(403);
    assert.equal(rejected.headers["set-cookie"], undefined);
    await post(viewer, "/login", { email: profile.email, password }).expect(200);
    await post(viewer, "/businesses", business("forbidden")).expect(403);
    const pending = await post(viewer, "/viewer/wait", {
      deviceId: "d9acf56d-a616-4487-90b8-19cb1671de47", deviceName: "Test device"
    }).expect(200);
    await post(viewer, "/viewer/wait", {
      deviceId: "0c5eed21-3140-473a-b5cd-650c613753bf", deviceName: "Excess device"
    }).expect(409);
    await post(outsider, "/host/approve", { viewerId: account.viewerId }).expect(404);
    await post(admin, "/host/approve", { viewerId: account.viewerId }).expect(200);
    const state = await viewer.get("/api/viewer/sessions/" + pending.body.id).expect(200);
    assert.equal(state.body.status, "approved");
    await post(admin, "/host/approve", { viewerId: account.viewerId }).expect(409);
    const team = await admin.get("/api/team").expect(200);
    assert.equal(team.body.sessions.length, 1);
    const businessPath = "/api/businesses/" + created.body.business.id;
    await outsider.get(businessPath).expect(403);
    const detail = await superAdmin.get(businessPath).expect(200);
    assert.equal(detail.body.sessions[0].id, pending.body.id);
    assert.ok(detail.body.audit.some(event => event.action === "Business onboarded"));
    await superAdmin.delete(businessPath + "/sessions/" + pending.body.id).set("Origin", origin).expect(204);
    await viewer.get("/api/viewer/sessions/" + pending.body.id).expect(404);
    const device = team.body.business.devices[0];
    await outsider.delete("/api/devices/" + device.id).set("Origin", origin).expect(404);
    await viewer.delete("/api/devices/" + device.id).set("Origin", origin).expect(403);
    await superAdmin.delete(businessPath + "/devices/" + device.id).set("Origin", origin).expect(204);
    await viewer.get("/api/viewer/sessions/" + pending.body.id).expect(404);
    const revoked = await admin.get("/api/team").expect(200);
    assert.equal(revoked.body.business.devices.length, 0);
    assert.equal(revoked.body.sessions.length, 0);
    await post(viewer, "/viewer/wait", {
      deviceId: "d9acf56d-a616-4487-90b8-19cb1671de47", deviceName: "Re-registered device"
    }).expect(200);
    await post(admin, "/host/approve", { viewerId: account.viewerId }).expect(200);
    const newPassword = "replacement-test-password";
    await patchViewer(admin, { password: newPassword }).expect(200);
    await viewer.get("/api/me").expect(401);
    await post(viewer, "/login", { email: profile.email, password }).expect(401);
    await post(viewer, "/login", { email: profile.email, password: newPassword }).expect(200);
    await patchViewer(admin, { enabled: false }).expect(200);
    await viewer.get("/api/me").expect(401);
    const stored = await Business.findById(created.body.business.id);
    assert.equal(stored.viewerCount, 1);
    assert.equal(stored.leases.length, 0);
  } finally {
    await mongoose.disconnect();
    await replica.stop();
  }
});
