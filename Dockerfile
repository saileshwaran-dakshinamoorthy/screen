FROM node:22-bookworm-slim AS build
WORKDIR /app
COPY package.json package-lock.json ./
COPY apps/api/package.json apps/api/package.json
COPY apps/portal/package.json apps/portal/package.json
RUN npm ci
COPY apps/portal apps/portal
RUN npm run build
RUN npm prune --omit=dev

FROM node:22-bookworm-slim
ENV NODE_ENV=production BIND_ADDRESS=0.0.0.0 PORT=3001 PORTAL_DIR=/app/apps/portal/dist
WORKDIR /app
COPY --from=build --chown=node:node /app/node_modules ./node_modules
COPY --from=build --chown=node:node /app/apps/portal/dist ./apps/portal/dist
COPY --chown=node:node apps/api/package.json apps/api/package.json
COPY --chown=node:node apps/api/src apps/api/src
USER node
EXPOSE 3001
CMD ["node", "apps/api/src/server.js"]
