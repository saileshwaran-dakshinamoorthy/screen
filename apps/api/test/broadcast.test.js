import test from "node:test";
import assert from "node:assert/strict";
import mongoose from "mongoose";
import request from "supertest";
import { MongoMemoryReplSet } from "mongodb-memory-server";
import { createApp } from "../src/app.js";
import { Broadcast, Business, User } from "../src/models.js";
import { passwordHash } from "../src/security.js";

test("same-business Receiver approval gates private broadcast signaling and closes on sign-out", { timeout: 120_000 }, async () => {
  const replica = await MongoMemoryReplSet.create({ replSet: { count: 1 } });
  try {
    await mongoose.connect(replica.getUri());
    await Promise.all([Broadcast.init(), Business.init(), User.init()]);
    const app = createApp();
    const password = "broadcast-test-password";
    const hashed = await passwordHash(password);
    const expiry = new Date(Date.now() + 3_600_000);
    const newBusiness = name => Business.create({
      name, expiresAt: expiry, licenseHash: name, limits: { viewers: 4, devices: 2, sessions: 1 }
    });
    const first = await newBusiness("First");
    const second = await newBusiness("Second");
    const account = (name, business, viewerId) => User.create({
      name, email: name + "@test.example", role: "viewer", business: business._id, viewerId, passwordHash: hashed
    });
    const sender = await account("sender", first, "VW-00112233");
    const receiver = await account("receiver", first, "VW-11223344");
    const outsider = await account("outside", second, "VW-22334455");
    const auth = async user => {
      const agent = request.agent(app);
      await mutate(agent, "post", "/login?portal=broadcast", { email: user.email, password }).expect(200);
      return agent;
    };
    function mutate(agent, verb, path, body) {
      return agent[verb]("/api" + path).set("Origin", "http://127.0.0.1:5173").send(body);
    }
    const from = await auth(sender);
    const to = await auth(receiver);
    const outside = await auth(outsider);
    const unrelatedLogin = await auth(receiver);
    const wait = "/broadcast/sender/wait";
    const approval = "/broadcast/receiver/approve";
    const { body } = await mutate(from, "post", wait, { deviceId: "2ab32060-a616-4487-90b8-19cb1671de47" }).expect(201);
    const room = "/broadcast/sessions/" + body.id;
    const sdp = "v=0\r\ns=test\r\n";
    assert.equal(body.status, "waiting");
    await mutate(to, "post", wait, { deviceId: "2ab32061-a616-4487-90b8-19cb1671de47" }).expect(409);
    await mutate(outside, "post", approval, { viewerId: sender.viewerId }).expect(404);
    await mutate(to, "post", "/host/approve", { viewerId: sender.viewerId }).expect(409);
    await from.get("/api/viewer/sessions/" + body.id).expect(404);
    await mutate(from, "put", room + "/offer", { sdp }).expect(409);
    await mutate(to, "post", approval, { viewerId: sender.viewerId }).expect(200);
    await from.get("/api" + room).expect(200, { id: body.id, status: "approved" });
    await unrelatedLogin.get("/api" + room).expect(404);
    await mutate(to, "put", room + "/offer", { sdp }).expect(403);
    await mutate(from, "put", room + "/offer", { sdp }).expect(204);
    await to.get("/api" + room).expect(200, { id: body.id, status: "approved", offer: sdp });
    await mutate(to, "put", room + "/answer", { sdp }).expect(204);
    await from.get("/api" + room).expect(200, { id: body.id, status: "approved", answer: sdp });
    await mutate(to, "post", "/logout").expect(204);
    await from.get("/api" + room).expect(404);
    assert.equal((await Business.findById(first._id)).leases.length, 0);
  } finally {
    await mongoose.disconnect();
    await replica.stop();
  }
});
