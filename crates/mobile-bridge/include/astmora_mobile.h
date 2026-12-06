/* Astmora Link Unified Mobile Bridge C-ABI (ai.astmora.moralink)
 * Shared by Android JNI (`apps/android`) and HarmonyOS NEXT C++ N-API (`apps/harmonyos`).
 * All returned `char*` pointers (except `astmora_bundle_id`) MUST be freed with `astmora_string_free`.
 */
#ifndef ASTMORA_MOBILE_H
#define ASTMORA_MOBILE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct AstmoraMobileHandle AstmoraMobileHandle;

/* Returns static null-terminated bundle ID ("ai.astmora.moralink"). Do NOT free. */
const char *astmora_bundle_id(void);

/* Unified Rust RoutePlanner for Android (450-route Binder cap) & HarmonyOS (API 18/20/23 budgets).
 * Input: JSON `RoutePlanRequest`. Returns JSON `{ "ok": true, "plan": ... }` or `{ "ok": false, "error": ... }`.
 */
char *astmora_plan_routes_json(const char *req_json);

/* Starts the mobile core runtime (`mode`: "full" | "console" | "node"), including the local
 * loopback HTTP Console API (`127.0.0.1:<port>` with random per-launch Bearer token).
 * Returns NULL on invalid config or startup failure.
 */
AstmoraMobileHandle *astmora_start(const char *cfg_json);

/* Returns live runtime status JSON: `{ ok, bundle_id, mode, node_id, console_url, console_token, vpn_active }`. */
char *astmora_status_json(const AstmoraMobileHandle *handle);

/* Probes control-plane liveness (4s WS Ping watchdog) and wakes reconnect supervisor immediately
 * after network roam (Wi-Fi/5G) or app foreground resume. Returns 1 if poked, 0 otherwise.
 */
int32_t astmora_poke_reconnect(const AstmoraMobileHandle *handle);

/* Live-updates mobile AI sovereignty policy (`allow_ai_agent`, `agent_virtual_only`),
 * persists to `mobile.json`, and applies immediately to the running `NodeRuntime`.
 * Returns 1 on success, 0 otherwise.
 */
int32_t astmora_update_policy(
    const AstmoraMobileHandle *handle,
    int32_t allow_ai_agent,
    int32_t agent_virtual_only);

/* Takes ownership of a duplicated/detached TUN file descriptor (`tun_fd`), adopts it via `OwnedFd`
 * (always closed on error/stop), and launches the on-demand zero-trust `TunRouter`.
 */
char *astmora_vpn_start_fd(
    const AstmoraMobileHandle *handle,
    int32_t tun_fd,
    uint16_t mtu,
    const char *vpn_cfg_json);

/* Stops the active TUN router (if any) without tearing down the Console / Node handle. Returns 0 on success. */
int32_t astmora_vpn_stop(const AstmoraMobileHandle *handle);

/* Stops all background tasks, closes TUN/PeerLinks, and frees the handle. Safe with NULL. */
void astmora_stop(AstmoraMobileHandle *handle);

/* Frees any heap string returned by `astmora_*_json` or `astmora_remote_take`. Safe with NULL. */
void astmora_string_free(char *ptr);

/* Optional synchronous domestic DoH callback used by Split DNS when direct UDP/53 is blocked.
 * Must write the DNS wire reply into `out_ptr` (up to `out_cap`) and return its length (>= 12),
 * or return <= 0 on failure.
 */
typedef int32_t (*astmora_exit_dns_doh_cb)(
    const uint8_t *query_ptr,
    uintptr_t query_len,
    uint8_t *out_ptr,
    uintptr_t out_cap);

void astmora_set_exit_dns_doh_cb(astmora_exit_dns_doh_cb cb);

/* Blocks up to wait_ms for a Web-console remote-control request.
 * Returns a heap JSON string, or an empty string when none is waiting. Free with astmora_string_free.
 */
char *astmora_remote_take(uint32_t wait_ms);

/* Completes a request from astmora_remote_take. result_json is {ok:true,result} or {ok:false,error}.
 * Returns 1 when the waiting console call was released.
 */
int32_t astmora_remote_complete(const char *request_id, const char *result_json);

#ifdef __cplusplus
}
#endif

#endif /* ASTMORA_MOBILE_H */
