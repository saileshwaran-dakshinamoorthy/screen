# Guide Bot on AWS

`service.yaml` serves the React portal and Node API together on ECS Fargate, behind an HTTPS Application Load Balancer. It uses an existing VPC, at least two public subnets, private subnets with outbound connectivity, an ACM certificate, and a MongoDB Atlas replica set. `turn.yaml` optionally deploys a separate UDP coturn relay on EC2. The Windows apps run on the host and viewer PCs.

1. Create an ECR repository. From the repository root, build `docker build -t guide-bot .`, authenticate Docker to ECR, tag, and push the image. Use its immutable `repository@sha256:...` URI for `ImageUri`.
2. Create an AWS Secrets Manager JSON secret containing `MONGODB_URI` and a private random `PAIRING_ENCRYPTION_KEY` encoded as 64 hexadecimal characters. Create another with `BOOTSTRAP_EMAIL` and a strong `BOOTSTRAP_PASSWORD`. Supply their ARNs as template parameters. For customer-managed KMS keys, add the corresponding `kms:Decrypt` permission to the execution role. Keep the pairing key stable across task replacements; changing it invalidates stored media keys.
3. Validate `service.yaml` with CloudFormation, then deploy it with the parameters listed in the template and `CAPABILITY_IAM`. Deployment creates billable AWS resources. No resources are created by building this repository.
4. Point your domain's DNS alias at the output ALB DNS name. The domain must match the ACM certificate and the exact `AppOrigin` parameter. `/healthz` returns 200 only while MongoDB is connected.
5. Sign in and verify business onboarding, account quotas, device reservations, and approval. Set both bootstrap values to empty strings in the secret after the first successful login; retain the JSON keys while the task definition references them. Do not delete the referenced secret until the task definition stops referencing it. Secret changes take effect in newly started tasks.

The task runs as a non-root user, has no public IP, accepts port 3001 only from the ALB, and reads secrets at startup. Keep one replica while rate limits remain process-local. Deployments stop the old task before starting the replacement and can briefly interrupt the portal. A shared rate-limit store is required before adding replicas or enabling overlapping deployments. Private subnet routing must reach ECR, CloudWatch, Secrets Manager, and your Atlas endpoint; configure Atlas network access for that egress path.

Both templates pass local `cfn-lint`. They have not been deployed or verified in an AWS account. AWS rejected `ValidateTemplate` because the current IAM identity lacks `cloudformation:ValidateTemplate`; grant that read-only permission before cloud validation. Docker is not installed in the current development environment, so the container image has not been built here.

## STUN and TURN relay

Create a separate Secrets Manager JSON secret containing only `TURN_SHARED_SECRET`, a random 64-hex-character value. Deploy `turn.yaml` into a public subnet with `CAPABILITY_IAM`. Pass the resulting `TurnServer`, `TurnRealm` and dedicated `TurnSecret` outputs to the matching web-stack parameters. The relay's instance role can read only this relay secret, not the MongoDB or pairing keys.

The relay uses an Ubuntu 24.04 AMI, an Elastic IP, IMDSv2, authenticated temporary credentials, an allocation quota and bandwidth caps. Its security group exposes UDP 3478 and relay ports 49160–49260. SSH is not exposed; use Systems Manager for administration. Bootstrap masks coturn until authenticated configuration is written, then starts it and signals CloudFormation. Private/link-local peer ranges are denied. The default allocation cap is 100 and the per-user cap is 4; size the relay capacity and port range for the intended workload before production.

This transport currently uses TURN over UDP. A network that blocks UDP entirely requires an additional TCP/TLS relay transport implementation. Keep the relay secret stable for running sessions; coordinate secret rotation between the API and relay. Temporary credentials last up to 45 minutes, while desktop session revocation is enforced separately by the applications.

References: [coturn temporary credentials and configuration](https://github.com/coturn/coturn/blob/master/README.turnserver), [Ubuntu CloudFormation AMI parameters](https://documentation.ubuntu.com/aws/aws-how-to/instances/build-cloudformation-templates/).

## Windows updates

Host the signed MSI and update feed at the same HTTPS host, for example through S3 and CloudFront. The feed format is:

```json
{"version":"0.1.1","url":"https://updates.example.com/GuideBot-0.1.1-x64.msi","sha256":"<64 hexadecimal characters>"}
```

Build a versioned signed package with `installer/build.ps1 -Version 0.1.1 -CertificateThumbprint ... -SignTool ...`, optionally supplying an HTTPS RFC 3161 `-TimestampUrl`. The script signs the executables and bundled audio/video DLLs before packaging, then signs the MSI. The Rust executables and native shims use the static MSVC runtime; FFmpeg remains a shared DLL dependency. Dependency notices are included. The GPL software encoder also needs a compatible distribution license and complete corresponding-source preparation before publishing; see `crates/encode/native/README.md`.

From the installed Guide Bot directory, run `configure-update.ps1 -FeedUri ... -PublisherThumbprint ...` in administrator PowerShell. It protects the HKLM settings and registers a SYSTEM task that checks every six hours, deferring while desktop apps are open. `-WhatIf` previews configuration without registry/task changes. Run `configure-update.ps1 -Disable` before uninstalling to remove the configured task.

The updater refuses redirects, bounds feed/package sizes, checks SHA-256 and the pinned Authenticode signer, and verifies the MSI product name, upgrade code and version before installation. The temporary package stays locked against modification during verification and launch. An ACM website certificate does not supply the Windows publisher certificate. A real publisher certificate, domain and feed URL are still required. Signed installation, scheduled execution and upgrade behavior remain unverified; configuration has only been syntax-checked and previewed with `-WhatIf`.

AWS references: [ECS ALB integration](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/alb.html), [Secrets Manager environment injection](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/secrets-envvar-secrets-manager.html).
