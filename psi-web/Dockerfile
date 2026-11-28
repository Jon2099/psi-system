FROM node:24-bookworm-slim AS build
WORKDIR /build
COPY package.json package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY index.html tsconfig.json vite.config.ts ./
COPY src ./src
ARG VITE_AGENT_PATH=/agent/api/v1
ARG VITE_PSI_PATH=/api/v1
ARG VITE_FINANCE_PATH
ARG VITE_AGENT_SCOPES
RUN npm run build

FROM caddy:2-alpine
COPY --from=build /build/dist /srv
COPY <<'CADDY' /etc/caddy/Caddyfile
:8080 {
	root * /srv
	handle /assets/* {
		file_server
	}
	handle {
		try_files {path} /index.html
		file_server
	}
}
CADDY
