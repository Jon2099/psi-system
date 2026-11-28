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
ARG VITE_ACCOUNT_ISSUER
ARG VITE_BUSINESS_REFRESH
ARG VITE_OIDC_CLIENT_ID
ARG VITE_AGENT_RESOURCE
ARG VITE_PSI_RESOURCE
ARG VITE_FINANCE_RESOURCE
RUN npm run build

FROM caddy:2-alpine
COPY --from=build /build/dist /srv
COPY <<'CADDY' /etc/caddy/Caddyfile
:8080 {
	root * /srv
	header {
		Content-Security-Policy "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self' {$WORKBENCH_ACCOUNT_ORIGIN}; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
		X-Content-Type-Options nosniff
		Referrer-Policy no-referrer
	}
	handle /assets/* {
		@hashed path_regexp /assets/[^/]+-[A-Za-z0-9_-]{8}\.[A-Za-z0-9]+$
		header @hashed Cache-Control "public, max-age=31536000, immutable"
		file_server
	}
	handle {
		header Cache-Control "no-cache"
		try_files {path} /index.html
		file_server
	}
}
CADDY
