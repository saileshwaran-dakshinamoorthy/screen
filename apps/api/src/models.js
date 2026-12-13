import mongoose from "mongoose";
import { randomUUID } from "node:crypto";
const { Schema } = mongoose;
const ref = { type: Schema.Types.ObjectId, required: true };
const deviceSchema = new Schema({
  key: { type: String, required: true },
  viewer: ref,
  name: String,
  registeredAt: { type: Date, default: Date.now }
});
const leaseSchema = new Schema({
  viewer: ref,
  kind: { type: String, enum: ["broadcast"] },
  device: String,
  status: { type: String, enum: ["waiting", "approved"], default: "waiting" },
  expiresAt: Date,
  operator: Schema.Types.ObjectId
});
export const Business = mongoose.model("Business", new Schema({
  businessId: { type: String, default: () => "screen_biz_" + randomUUID() },
  name: { type: String, required: true },
  enabled: { type: Boolean, default: true },
  expiresAt: { type: Date, required: true },
  limits: {
    viewers: { type: Number, required: true },
    devices: { type: Number, required: true },
    sessions: { type: Number, required: true }
  },
  licenseHash: { type: String, required: true, select: false },
  viewerCount: { type: Number, default: 0 },
  devices: [deviceSchema],
  leases: [leaseSchema]
}, { timestamps: true, optimisticConcurrency: true }));

export const User = mongoose.model("User", new Schema({
  userId: { type: String, default: () => "screen_user_" + randomUUID() },
  email: { type: String, required: true, unique: true },
  name: { type: String, required: true },
  passwordHash: { type: String, required: true, select: false },
  role: { type: String, enum: ["super_admin", "business_admin", "viewer"], required: true },
  business: Schema.Types.ObjectId,
  viewerId: { type: String, unique: true, sparse: true },
  enabled: { type: Boolean, default: true }
}, { timestamps: true }));

export const Login = mongoose.model("Login", new Schema({
  tokenHash: { type: String, required: true, unique: true },
  user: ref,
  expiresAt: { type: Date, required: true, expires: 0 }
}));

export const Audit = mongoose.model("Audit", new Schema({
  action: { type: String, required: true },
  actor: ref,
  business: ref,
  target: String,
  createdAt: { type: Date, default: Date.now, index: true }
}));

const candidateSchema = new Schema({ kind: String, address: String }, { _id: false });
export const Pairing = mongoose.model("Pairing", new Schema({
  business: ref,
  viewer: ref,
  viewerLogin: ref,
  viewerDevice: { type: String, required: true },
  viewerCandidates: [candidateSchema],
  host: Schema.Types.ObjectId,
  hostLogin: Schema.Types.ObjectId,
  hostDevice: String,
  hostCandidates: [candidateSchema],
  permission: { type: String, enum: ["view_only", "control"] },
  sealedKey: { type: String, select: false },
  expiresAt: { type: Date, required: true, expires: 0 }
}, { optimisticConcurrency: true }));

export const Broadcast = mongoose.model("Broadcast", new Schema({
  business: ref,
  sender: ref,
  senderLogin: ref,
  receiver: Schema.Types.ObjectId,
  receiverLogin: Schema.Types.ObjectId,
  offer: String,
  answer: String,
  expiresAt: { type: Date, required: true, expires: 0 }
}, { optimisticConcurrency: true }));
