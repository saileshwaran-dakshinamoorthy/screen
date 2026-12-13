import test from "node:test";
import assert from "node:assert/strict";
import { passwordHash, passwordMatches, limitsAllow, liveLeases } from "../src/security.js";

test("passwords use salted derivation and reject incorrect credentials", async () => {
  const first = await passwordHash("a-strong-passphrase");
  const second = await passwordHash("a-strong-passphrase");
  assert.notEqual(first, second);
  assert.equal(await passwordMatches("a-strong-passphrase", first), true);
  assert.equal(await passwordMatches("wrong-password", first), false);
});
test("expired licenses and session reservations cannot remain active", () => {
  const now = new Date("2026-12-04T12:00:00Z");
  assert.equal(limitsAllow({ enabled: true, expiresAt: now }, now), false);
  assert.equal(limitsAllow({ enabled: false, expiresAt: new Date(now.getTime() + 1000) }, now), false);
  assert.equal(limitsAllow({ enabled: true, expiresAt: new Date(now.getTime() + 1000) }, now), true);
  assert.equal(liveLeases([{ expiresAt: now }, { expiresAt: new Date(now.getTime() + 1000) }], now).length, 1);
});
