import mongoose from "mongoose";

export const isLegacyBusiness = row => Boolean(row.businessId && !row.name);

export async function readLegacyBusinesses(rows) {
  const legacy = rows.filter(isLegacyBusiness);
  const ids = legacy.map(row => row.businessId);
  if (!ids.length) return new Map();
  const db = mongoose.connection.db;
  const scope = { businessId: { $in: ids } };
  const [subscriptions, licenses, viewers, devices, sessions] = await Promise.all([
    db.collection("subscriptions").find(scope, { projection: {
      businessId: 1, subscriptionId: 1, planName: 1, status: 1, expiryDate: 1, maxViewers: 1, maxDevices: 1, maxActiveSessions: 1
    } }).sort({ updatedAt: -1 }).toArray(),
    db.collection("licenses").find(scope, { projection: {
      businessId: 1, subscriptionId: 1, status: 1, expiresAt: 1
    } }).sort({ updatedAt: -1 }).toArray(),
    db.collection("users").aggregate([
      { $match: { ...scope, role: "VIEWER", status: "ACTIVE" } },
      { $group: { _id: "$businessId", count: { $sum: 1 } } }
    ]).toArray(),
    db.collection("devices").find({ ...scope, status: "ACTIVE" }, { projection: {
      businessId: 1, deviceId: 1, deviceName: 1
    } }).toArray(),
    db.collection("sessions").find({ ...scope, status: "ACTIVE", expiresAt: { $gt: new Date() } }, { projection: {
      businessId: 1, sessionId: 1, userId: 1, status: 1, expiresAt: 1
    } }).toArray()
  ]);
  const now = new Date();
  return new Map(legacy.map(row => {
    const id = row.businessId;
    const subscription = subscriptions.find(item => item.businessId === id && item.subscriptionId === row.subscriptionId);
    const license = licenses.find(item => item.businessId === id && item.subscriptionId === subscription?.subscriptionId);
    const dates = [subscription?.expiryDate, license?.expiresAt].filter(value => value instanceof Date);
    const expiresAt = dates.length ? new Date(Math.min(...dates)) : undefined;
    const expired = expiresAt && expiresAt <= now || [subscription?.status, license?.status].includes("EXPIRED");
    const enabled = row.status === "ACTIVE" && subscription?.status === "ACTIVE" && license?.status === "ACTIVE";
    const live = sessions.filter(item => item.businessId === id).map(item => ({
      id: item.sessionId, viewer: item.userId, status: item.status.toLowerCase(), expiresAt: item.expiresAt
    }));
    return [id, {
      business: {
        id: String(row._id), name: row.businessName, publicId: id, readOnly: true, enabled, expiresAt,
        licenseStatus: !subscription || !license ? "Needs setup" : expired ? "Expired" : enabled ? "Active" : "Disabled",
        planName: subscription?.planName,
        limits: subscription && { viewers: subscription.maxViewers, devices: subscription.maxDevices, sessions: subscription.maxActiveSessions },
        viewerCount: viewers.find(item => item._id === id)?.count ?? 0,
        devices: devices.filter(item => item.businessId === id).map(item => ({ id: item.deviceId, name: item.deviceName })),
        activeSessions: live.length
      },
      sessions: live
    }];
  }));
}

export async function readLegacyAudit(businessId) {
  const events = await mongoose.connection.db.collection("auditLogs")
    .find({ businessId }, { projection: { action: 1, userId: 1, entityId: 1, createdAt: 1 } })
    .sort({ createdAt: -1 }).limit(50).toArray();
  return events.map(event => ({
    id: String(event._id), action: event.action, actor: event.userId, target: event.entityId, createdAt: event.createdAt
  }));
}
