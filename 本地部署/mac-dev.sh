#!/usr/bin/env bash
set -euo pipefail

workspace=$(cd "$(dirname "$0")/.." && pwd)
profile="$workspace/本地部署/.local/mac-dev"
keys="$profile/tls"
agent="$workspace/psi-agent/target/debug/psi-agent-service"
services=(psi-api psi-worker finance-api agent-api agent-worker agent-gateway)
if [[ -f "$profile/account.env" ]]; then services=(account-api "${services[@]}"); fi

start() {
  local service=$1 pid_file="$profile/$1.pid"
  shift
  if [[ -f "$pid_file" ]] && kill -0 "$(cat "$pid_file")" 2>/dev/null; then
    printf '%s 已运行\n' "$service"
    return
  fi
  nohup "$@" </dev/null >"$profile/$service.log" 2>&1 &
  printf '%s\n' "$!" >"$pid_file"
}

stop() {
  local service=$1 pid_file="$profile/$1.pid" pid command
  [[ -f "$pid_file" ]] || return 0
  pid=$(cat "$pid_file")
  command=$(ps -p "$pid" -o command= || true)
  case "$command" in
    "$workspace"/psi-agent/target/debug/psi-agent-service*|"$workspace"/psi-server/target/debug/psi-*|"$workspace"/finance-server/target/debug/finance-server*|"$workspace"/account-server/target/debug/account-api*)
      kill -TERM "$pid" 2>/dev/null || true
      ;;
  esac
  unlink "$pid_file"
}

action=${1:-start}
if [[ "$action" == stop ]]; then
  for service in "${services[@]}"; do stop "$service"; done
  exit 0
fi
if [[ "$action" == status ]]; then
  for service in "${services[@]}"; do
    pid_file="$profile/$service.pid"
    if [[ -f "$pid_file" ]] && kill -0 "$(cat "$pid_file")" 2>/dev/null; then
      printf '%s %s\n' "$service" "$(cat "$pid_file")"
    else
      printf '%s 已停止\n' "$service"
    fi
  done
  exit 0
fi
if [[ "$action" != start && "$action" != run && "$action" != web ]]; then
  printf '用法: bash 本地部署/mac-dev.sh [run|start|web|status|stop]\n' >&2
  exit 2
fi

umask 077
set -a
source "$profile/database.env"
source "$profile/service.env"
if [[ -f "$workspace/psi-agent/.env.local" ]]; then source "$workspace/psi-agent/.env.local"; fi
if [[ -f "$profile/agent-nacos.env" ]]; then source "$profile/agent-nacos.env"; fi
if [[ -f "$profile/account.env" ]]; then source "$profile/account.env"; fi
set +a

if [[ "${PSI_MAC_DEV_LOCAL_CONFIG:-0}" == 1 ]]; then
  unset ACCOUNT_NACOS_ADDR ACCOUNT_NACOS_USERNAME ACCOUNT_NACOS_PASSWORD
  unset AGENT_NACOS_URL AGENT_NACOS_USERNAME AGENT_NACOS_PASSWORD AGENT_NACOS_MODELS_DATA_ID
fi

if [[ "$action" == web ]]; then
  export PSI_MAC_DEV=1 VITE_ACCOUNT_ISSUER="$ACCOUNT_ISSUER" VITE_OIDC_CLIENT_ID="${PSI_DEV_OIDC_CLIENT_ID:-psi-mac-dev-web}"
  export VITE_AGENT_PATH=/agent/api/v1 VITE_FINANCE_PATH=/finance/api/v1
  export VITE_AGENT_SCOPES='offline_access psi.inventory.read psi.lot.read psi.order.read psi.member.read finance.items.read finance.allocations.read finance.instructions.read finance.differences.read finance.member.read account.self.read'
  exec npm --prefix "$workspace/psi-web" run dev -- --host 127.0.0.1 --port 5173 --strictPort
fi

if [[ -f "$profile/account.env" ]]; then
  start account-api "$workspace/account-server/target/debug/account-api"
fi

start psi-api env DATABASE_URL="$PSI_BUSINESS_DATABASE_URL" \
  PSI_CERT_FILE="$keys/psi-server.crt" PSI_KEY_FILE="$keys/psi-server.key" \
  PSI_HTTP_ADDR=127.0.0.1:56809 PSI_MCP_ADDR=127.0.0.1:56810 \
  PSI_MCP_CA_FILE="$ACCOUNT_CA_FILE" PSI_MCP_CERT_FILE="$keys/psi-server.crt" PSI_MCP_KEY_FILE="$keys/psi-server.key" \
  "$workspace/psi-server/target/debug/psi-api"
start psi-worker env DATABASE_URL="$PSI_BUSINESS_DATABASE_URL" FINANCE_GRPC_URL=https://localhost:56813 \
  FINANCE_CA_FILE="$ACCOUNT_CA_FILE" PSI_CERT_FILE="$keys/psi-server.crt" PSI_KEY_FILE="$keys/psi-server.key" \
  "$workspace/psi-server/target/debug/psi-worker"
start finance-api env FINANCE_HTTP_ADDR=127.0.0.1:56811 FINANCE_MCP_ADDR=127.0.0.1:56812 \
  FINANCE_GRPC_ADDR=127.0.0.1:56813 FINANCE_PSI_ORGS="${PSI_MAC_DEV_ORG_ID:-}" \
  FINANCE_ACCOUNT_URL="$ACCOUNT_GRPC_URL" FINANCE_WORKLOAD_CA="$ACCOUNT_CA_FILE" \
  FINANCE_WORKLOAD_CERT="$keys/finance-server.crt" FINANCE_WORKLOAD_KEY="$keys/finance-server.key" \
  "$workspace/finance-server/target/debug/finance-server" serve
start agent-api env AGENT_MTLS_CERT="$keys/agent-api.crt" AGENT_MTLS_KEY="$keys/agent-api.key" \
  AGENT_HTTP_BIND=127.0.0.1:56805 AGENT_INTERNAL_BIND=127.0.0.1:56806 \
  AGENT_WORKER_EVIDENCE_URL=https://localhost:56807/internal/evidence "$agent" api
start agent-worker env AGENT_MTLS_CERT="$keys/agent-worker.crt" AGENT_MTLS_KEY="$keys/agent-worker.key" \
  AGENT_INTERNAL_BIND=127.0.0.1:56807 AGENT_PROBE_BIND=127.0.0.1:56827 \
  AGENT_GATEWAY_URL=https://localhost:56808/mcp AGENT_VAULT_URL=https://localhost:56806/internal/vault "$agent" worker
start agent-gateway env AGENT_MTLS_CERT="$keys/agent-gateway.crt" AGENT_MTLS_KEY="$keys/agent-gateway.key" \
  AGENT_INTERNAL_BIND=127.0.0.1:56808 AGENT_PROBE_BIND=127.0.0.1:56826 \
  AGENT_ACCOUNT_MCP_URL="${AGENT_ACCOUNT_MCP_URL:-https://localhost:19443/mcp}" AGENT_PSI_MCP_URL=https://localhost:56810/mcp \
  AGENT_FINANCE_MCP_URL=https://localhost:56812/mcp "$agent" gateway

if [[ "$action" == run ]]; then
  trap 'for service in "${services[@]}"; do stop "$service"; done; exit 0' INT TERM
  wait
fi
