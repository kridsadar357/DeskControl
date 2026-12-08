# Deploying `rdesk-relay` on TarDEV (WSL2 Ubuntu 24.04 + Docker + Cloudflare Tunnel)

## Overview

`rdesk-relay` is a stateless in-memory rendezvous and encrypted-ciphertext WebSocket relay server.
- Binds strictly to `127.0.0.1:7480` on the Docker host (`0.0.0.0:7480` inside the container).
- Avoids all existing reserved ports (`22, 53, 443, 3010, 4101, 4230, 5434, 5436, 5439, 5441-5443, 5450, 6380, 6390, 9000, 9010, 9011, 15432, 19464, 20241`).
- Memory limit capped at `128m` (typical idle RSS is under 15 MB; no database required).
- `json-file` log rotation (`max-size: 10m`, `max-file: 3`).
- Never decrypts traffic: peers authenticate via Ed25519 identity binding and encrypt all screen/input/file/chat payloads end-to-end using Noise (`Noise_XX_25519_ChaChaPoly_BLAKE2s`).

## 1. Build and Start the Relay Container

From the repository root inside WSL2 Ubuntu 24.04:

```bash
cd /mnt/c/dev/rdesk/deploy   # or wherever the repo is cloned/copied on TarDEV
docker compose up -d --build
```

Verify the container is running and healthy:

```bash
docker compose ps
docker stats --no-stream rdesk-relay
curl -fsS http://127.0.0.1:7480/healthz
# Expected output: ok
```

Confirm it is bound strictly to loopback (`127.0.0.1:7480`):

```bash
ss -tlnp | grep 7480
```

## 2. Expose via Existing Cloudflare Tunnel (`cloudflared`)

Add a new ingress rule to your existing Cloudflare Tunnel configuration (either in the Cloudflare Zero Trust Dashboard or your tunnel `config.yml`), **before** the final catch-all `http_status:404` rule:

```yaml
ingress:
  - hostname: rdesk-relay.riki-api.online
    service: http://localhost:7480
  # ... existing rules ...
  - service: http_status:404
```

Then:
1. Create the DNS CNAME record pointing `rdesk-relay.riki-api.online` to `<TUNNEL_UUID>.cfargotunnel.com` (if not using the dashboard route).
2. Reload or restart `cloudflared` according to your tunnel setup so the new hostname takes effect.
3. Verify external WebSocket reachability from a client machine:

```bash
curl -fsS https://rdesk-relay.riki-api.online/healthz
```

4. In `rdesk` Settings on Windows hosts and viewers, set **Rendezvous Relay WebSocket URL** to:

```
wss://rdesk-relay.riki-api.online/ws
```

## Optional: Direct UDP STUN Reflector

If you ever expose the relay directly on a VPS without Cloudflare Tunnel in front, you can also pass `RDESK_UDP_BIND=0.0.0.0:7481` to enable the built-in UDP NAT-reflexive address reflector for internet UDP hole punching. Behind Cloudflare Tunnel, peers automatically try direct LAN TCP / LAN UDP first and fall back to `wss://`.
