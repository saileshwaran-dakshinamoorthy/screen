# Guide Bot web workspace

The business portal uses React and Vite. The backend uses Node.js, Express, and MongoDB through Mongoose. The Rust desktop workspace remains alongside the web applications.

## Local setup

Use Node.js 22.12 or newer and a MongoDB replica set, including MongoDB Atlas. Transactions enforce Viewer, device, and session quotas. A standalone MongoDB server is rejected at startup.

1. Run `npm install` in the repository root.
2. Copy `apps/api/.env.example` to `apps/api/.env`.
3. Set `MONGODB_URI`, bootstrap email, and a bootstrap password of at least 12 characters. Keep this file private.
4. Run `npm run api` in one terminal.
5. Run `npm run portal` in another terminal.
6. Open `http://127.0.0.1:5173` and sign in with the bootstrap credentials.
7. Remove the bootstrap credentials from the environment after the first successful launch.

The Super Admin creates a business, its Business Admin, subscription limits, expiry, and license. The license is returned once during onboarding. Open a business's details to see license status, devices, live reservations, and recent admin audit events, or to revoke a device or reservation. Audit history starts when this feature is deployed.

Business Admins can create Viewers, edit their profiles, reset their passwords, and enable or disable them. A password reset signs the Viewer out and ends their reservations. Disabled accounts continue to occupy their permanent account allocation. The API derives the Business Admin's business from the authenticated account.

The portal signs in administrators using the existing HTTP-only session cookie. Viewer sign-in stays in the native app. When a portal session expires, sign in again.

Viewer IDs use `VW-XXXXXXXX`. Portal buttons open the installed Windows apps using registered `guidebot-viewer` / `guidebot-host` activation URLs. The Viewer signs in natively and reserves a waiting request for three minutes. The Host signs in with a same-business account, enters the Viewer ID, and approves locally. It separately chooses view-only or control permission. The application connects automatically after approval.

Native requests are bound to the two application login sessions. The backend exchanges bounded IP candidates and a fresh 256-bit media key only after local approval. Keys are encrypted in MongoDB with AES-256-GCM. Set a private, stable, 64-hex-character `PAIRING_ENCRYPTION_KEY` in production, consistently across backend restarts. Plain HTTP is allowed by the native client only on loopback. API and portal must share the exact configured origin.

Approved sessions expire after 30 minutes or license expiry, whichever occurs first. Pending requests count against concurrent session capacity. A persisted Windows profile UUID, scoped to the account, identifies native devices. Super Admins can edit subscription limits, expiry and enabled status. Business Admins can remove devices, revoke reservations, and enable or disable Viewer accounts. Those changes release affected reservations and are enforced by native background polling. Verification older than five seconds stops desktop sharing. Signing out either application removes the paired reservation transactionally.

Optional `TURN_SERVER`, `TURN_SHARED_SECRET` and `TURN_REALM` settings let the API issue short-lived coturn REST credentials to licensed accounts; `STUN_SERVER` can be configured independently. Addresses use literal `IP:port` / `[IPv6]:port`. The shared secret is never returned to a client. Temporary TURN credentials expire within 45 minutes or license expiry; revoking an application session does not retroactively invalidate a previously issued coturn credential. Relay quotas also apply at coturn.

The legacy browser reservation endpoints remain available for API compatibility tests. They cannot approve native desktop requests. The portal now launches the native flow instead of creating browser-only reservations.

## Browser Sender and Receiver

Open **Sender** and **Receiver** from the portal sign-in page. Use separate browser profiles or computers and sign in with two Viewer accounts from the same business. On Sender, select a screen and share the permanent Viewer ID. On Receiver, enter that ID and select **Approve connection**. The browser sends the selected screen once Receiver approves and the WebRTC connection is ready.

Broadcast uses a separate `/api/broadcast` signaling flow and consumes the Sender's existing device and session allowance. Receiver approval requires its own Viewer login but consumes no extra seat. It does not grant remote input control. Both peers use the API's configured STUN and TURN service. Use HTTPS for browser capture outside loopback.

## Verification

Run `npm test` for password and expiry tests and `npm run build` for the React production build. Run `npm run test:integration --workspace apps/api` for business isolation, concurrent account quotas, device limits, desktop login binding, approval gating, encrypted keys, temporary TURN credentials and revocation tests. That command downloads a MongoDB test binary and starts a temporary local replica set.

## Deployment

Serve the portal and API under the same HTTPS origin, proxying `/api` to the Node backend. Set `APP_ORIGIN` to that exact origin and `NODE_ENV=production` for secure cookies. The API binds to loopback. Keep MongoDB credentials and the pairing encryption key in the deployment's secret configuration. The current rate limiter uses process-local memory, so distributed deployment needs a shared limiter store.

The root Dockerfile packages the portal and API together. The container opts into `BIND_ADDRESS=0.0.0.0`; the local default remains loopback. See [AWS deployment](deploy/aws/README.md) for the Fargate template, HTTPS configuration and current validation limits.
