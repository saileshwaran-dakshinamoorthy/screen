import mongoose from "mongoose";
import { createApp } from "./app.js";
import { Audit, Broadcast, User, Business, Login, Pairing } from "./models.js";
import { passwordHash } from "./security.js";
import express from "express";
import { setServers } from "node:dns";
import { resolve } from "node:path";

const uri = process.env.MONGODB_URI;
if (!uri) throw new Error("Set MONGODB_URI in apps/api/.env");
const dnsServers = process.env.MONGODB_DNS_SERVERS;
if (uri.startsWith("mongodb+srv://") && dnsServers) {
  setServers(dnsServers.split(",").map(server => server.trim()));
}
await mongoose.connect(uri, { serverSelectionTimeoutMS: 5000 });
const hello = await mongoose.connection.db.admin().command({ hello: 1 });
if (!hello.setName && hello.msg !== "isdbgrid") {
  throw new Error("MongoDB must use a replica set or sharded cluster for entitlement transactions");
}
await Promise.all([User.init(), Business.init(), Login.init(), Pairing.init(), Audit.init(), Broadcast.init()]);
if (process.env.BOOTSTRAP_EMAIL && process.env.BOOTSTRAP_PASSWORD) {
  if (process.env.BOOTSTRAP_PASSWORD.length < 12) throw new Error("Bootstrap password needs at least 12 characters");
  if (!await User.exists({ role: "super_admin" })) {
    await User.create({
      email: process.env.BOOTSTRAP_EMAIL.toLowerCase(), name: "Super Admin", role: "super_admin",
      passwordHash: await passwordHash(process.env.BOOTSTRAP_PASSWORD)
    });
  }
}
const port = Number(process.env.PORT || 3001);
if (process.env.NODE_ENV === "production" && !process.env.APP_ORIGIN?.startsWith("https://")) {
  throw new Error("Production APP_ORIGIN must use HTTPS");
}
if (process.env.NODE_ENV === "production" && !process.env.PAIRING_ENCRYPTION_KEY) throw new Error("Production requires PAIRING_ENCRYPTION_KEY");
const app = createApp({
  origin: process.env.APP_ORIGIN,
  secure: process.env.NODE_ENV === "production",
  trustProxy: process.env.TRUST_PROXY_HOPS === "1" ? 1 : false,
  pairingKey: process.env.PAIRING_ENCRYPTION_KEY,
  ice: { stunServer: process.env.STUN_SERVER, turnServer: process.env.TURN_SERVER, turnSecret: process.env.TURN_SHARED_SECRET, realm: process.env.TURN_REALM }
});
if (process.env.PORTAL_DIR) {
  const directory = resolve(process.env.PORTAL_DIR);
  app.use(express.static(directory, { index: "index.html" }));
}
const server = app.listen(port, process.env.BIND_ADDRESS || "127.0.0.1", () => console.log("Guide Bot API listening on port " + port));
for (const signal of ["SIGINT", "SIGTERM"]) process.on(signal, () => {
  const deadline = setTimeout(() => process.exit(1), 20_000);
  deadline.unref();
  server.close(async () => { await mongoose.disconnect(); process.exit(0); });
});
