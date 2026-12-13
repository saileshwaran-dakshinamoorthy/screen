// Local, disposable desktop integration fixture. Never used by the API server.
import mongoose from "mongoose";
import { MongoMemoryReplSet } from "mongodb-memory-server";
import { randomBytes } from "node:crypto";
import { existsSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { createApp } from "../src/app.js";
import { Business, User, Login, Pairing } from "../src/models.js";
import { passwordHash } from "../src/security.js";

const fixture = resolve("target/business-fixture.json");
const stopFile = resolve("target/business-fixture.stop");
if (existsSync(fixture) || existsSync(stopFile)) throw new Error("Remove stale fixture files before starting a new test");
const replica = await MongoMemoryReplSet.create({ replSet: { count: 1 } });
let server;
let stopping = false;
async function stop() {
  if (stopping) return;
  stopping = true;
  clearInterval(watchdog);
  if (server) await new Promise(done => server.close(done));
  await mongoose.disconnect();
  await replica.stop();
}
await mongoose.connect(replica.getUri());
await Promise.all([Business.init(), User.init(), Login.init(), Pairing.init()]);
const business = await Business.create({ name: "Disposable desktop test", expiresAt: new Date(Date.now() + 3600_000), limits: { viewers: 1, devices: 2, sessions: 1 }, licenseHash: "local-test" });
const password = randomBytes(24).toString("hex"), encrypted = await passwordHash(password);
const viewerId = "VW-1234ABCD";
await User.create([
  { name: "Test Viewer", email: "viewer@desktop.test", role: "viewer", business: business._id, viewerId, passwordHash: encrypted },
  { name: "Test Host", email: "host@desktop.test", role: "business_admin", business: business._id, passwordHash: encrypted }
]);
const origin = "http://127.0.0.1:13002";
server = createApp({ origin }).listen(13002, "127.0.0.1", () => {
  writeFileSync(fixture, JSON.stringify({ origin, viewerId, password }), { flag: "wx", mode: 0o600 });
  console.log("Disposable business API ready on loopback");
});
const deadline = Date.now() + 5 * 60_000;
const watchdog = setInterval(async () => {
  if (existsSync(stopFile) || Date.now() >= deadline) await stop();
}, 500);
process.on("SIGINT", stop);
