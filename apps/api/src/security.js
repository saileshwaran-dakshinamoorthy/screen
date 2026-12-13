import { randomBytes, scrypt as derive, timingSafeEqual, createHash } from "node:crypto";
import { promisify } from "node:util";
const scrypt = promisify(derive);

export const token = () => randomBytes(32).toString("hex");
export const hash = value => createHash("sha256").update(value).digest("hex");
export async function passwordHash(password) {
  const salt = randomBytes(16).toString("hex");
  const key = await scrypt(password, salt, 64);
  return salt + ":" + key.toString("hex");
}
export async function passwordMatches(password, stored) {
  const [salt, expected] = stored.split(":");
  const key = await scrypt(password, salt, 64);
  const decoded = Buffer.from(expected, "hex");
  return decoded.length === key.length && timingSafeEqual(key, decoded);
}

export function limitsAllow(business, now = new Date()) {
  return business.enabled && business.expiresAt > now;
}
export const liveLeases = (leases, now = new Date()) => leases.filter(lease => lease.expiresAt > now);
