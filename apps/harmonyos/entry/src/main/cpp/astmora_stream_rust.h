#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct {
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    uint32_t config_gen;
    uint64_t received_frames;
    uint64_t decoded_frames;
    uint64_t fec_recovered_frames;
    uint64_t video_packets;
    uint64_t audio_packets;
    int32_t rtt_ms;
    uint32_t ended;
    uint32_t cursor_shape;
    uint32_t has_remote_clipboard;
} MdViewerStats;

typedef struct {
    uint32_t connected;
    uint32_t enc_width;
    uint32_t enc_height;
    uint32_t fps;
    uint64_t sent_frames;
    uint64_t sent_audio_packets;
    int32_t rtt_ms;
    uint32_t control_enabled;
    uint64_t actions_dispatched;
    uint64_t session_epoch;
} MdHostStats;

typedef struct {
    uint32_t kind;
    uint32_t x0;
    uint32_t y0;
    uint32_t x1;
    uint32_t y1;
    uint32_t duration_ms;
    uint32_t global_action;
} MdHostAction;

#ifdef __cplusplus
static_assert(sizeof(MdViewerStats) == 72, "MdViewerStats layout mismatch");
static_assert(offsetof(MdViewerStats, ended) == 60, "MdViewerStats ended offset");
static_assert(offsetof(MdViewerStats, cursor_shape) == 64, "MdViewerStats cursor_shape offset");
static_assert(offsetof(MdViewerStats, has_remote_clipboard) == 68, "MdViewerStats clipboard offset");
static_assert(sizeof(MdHostStats) == 56, "MdHostStats layout mismatch");
static_assert(offsetof(MdHostStats, actions_dispatched) == 40, "MdHostStats actions offset");
static_assert(offsetof(MdHostStats, session_epoch) == 48, "MdHostStats epoch offset");
static_assert(sizeof(MdHostAction) == 28, "MdHostAction layout mismatch");
static_assert(offsetof(MdHostAction, global_action) == 24, "MdHostAction global offset");
#endif

void md_set_identity_hint(const char *seed, const char *hostname);
void md_set_platform_hint(const char *platform);

int32_t md_probe_lan(
    const char *local_ipv4_csv,
    const char *extra_targets_csv,
    uint16_t port,
    uint32_t timeout_ms,
    uint8_t *out_buf,
    size_t out_cap);

bool md_compute_encode_dims(
    uint32_t phys_w,
    uint32_t phys_h,
    uint32_t max_long_edge,
    uint16_t *out_w,
    uint16_t *out_h);

bool md_extract_sps_pps(
    const uint8_t *au,
    size_t au_len,
    uint8_t *sps_out,
    size_t sps_cap,
    size_t *sps_len_out,
    uint8_t *pps_out,
    size_t pps_cap,
    size_t *pps_len_out);

uint64_t md_viewer_connect_prefs(
    const char *addr,
    uint32_t fps,
    uint32_t bitrate,
    uint8_t parity,
    bool audio_enabled,
    uint32_t virtual_display_mode,
    uint16_t req_w,
    uint16_t req_h,
    uint8_t *err_buf,
    size_t err_cap);

int32_t md_viewer_pop_video(
    uint64_t h,
    uint8_t *out_buf,
    size_t out_cap,
    uint32_t *out_frame_id,
    uint64_t *out_pts_us,
    uint16_t *out_w,
    uint16_t *out_h,
    uint32_t *out_config_gen,
    uint8_t *out_idr,
    uint32_t timeout_ms);

void md_viewer_mark_decoded(uint64_t h, uint32_t frame_id, uint64_t decode_us);

int32_t md_viewer_pop_audio(
    uint64_t h,
    uint8_t *out_buf,
    size_t out_cap,
    uint32_t timeout_ms);

void md_viewer_request_idr(uint64_t h);
bool md_viewer_send_pointer(uint64_t h, uint16_t x, uint16_t y);
bool md_viewer_send_relative_pointer(uint64_t h, int32_t dx, int32_t dy);
bool md_viewer_send_button(uint64_t h, uint8_t button, bool pressed);
bool md_viewer_send_wheel(uint64_t h, int16_t delta);
bool md_viewer_send_key(uint64_t h, uint16_t scan_code, bool pressed);
bool md_viewer_send_reset(uint64_t h);
bool md_viewer_select_next_display(uint64_t h);
bool md_viewer_select_display(uint64_t h, const char *name);
bool md_viewer_request_resolution(uint64_t h, uint16_t w, uint16_t h_px, uint16_t scale);
bool md_viewer_set_audio_enabled(uint64_t h, bool enabled);
bool md_viewer_offer_clipboard(uint64_t h, const char *text);
bool md_viewer_paste_text(uint64_t h, const char *text);
int32_t md_viewer_take_clipboard(uint64_t h, uint8_t *out_buf, size_t out_cap);
int32_t md_viewer_displays_json(uint64_t h, uint8_t *out_buf, size_t out_cap);
bool md_viewer_stats(uint64_t h, MdViewerStats *out);
void md_viewer_stop_and_destroy(uint64_t h);

uint64_t md_host_start(
    const char *bind_addr,
    uint16_t enc_w,
    uint16_t enc_h,
    uint32_t phys_w,
    uint32_t phys_h,
    uint32_t fps,
    uint32_t bitrate,
    uint8_t parity,
    uint8_t *err_buf,
    size_t err_cap);

bool md_host_update_geometry(
    uint64_t h,
    uint16_t enc_w,
    uint16_t enc_h,
    uint32_t phys_w,
    uint32_t phys_h);

void md_host_reset_encoder(uint64_t h);
void md_host_disconnect_peer(uint64_t h);
bool md_host_offer_clipboard(uint64_t h, const char *text);
int32_t md_host_take_clipboard(uint64_t h, uint8_t *out_buf, size_t out_cap);

bool md_host_submit_video(
    uint64_t h,
    const uint8_t *data,
    size_t len,
    uint64_t pts_us,
    bool is_idr,
    bool is_codec_config);

bool md_host_submit_audio(
    uint64_t h,
    const uint8_t *pcm,
    size_t len,
    uint32_t rate,
    uint8_t channels);

bool md_host_take_idr_request(uint64_t h);
uint32_t md_host_take_bitrate_update(uint64_t h);
void md_host_set_control_enabled(uint64_t h, bool enabled);
bool md_host_pop_action(uint64_t h, MdHostAction *out, uint32_t timeout_ms);
bool md_host_stats(uint64_t h, MdHostStats *out);
bool md_host_wants_audio(uint64_t h);
bool md_host_enable_file_drop(uint64_t h, const char *dir);
int32_t md_host_take_received_file(uint64_t h, uint8_t *out_buf, size_t out_cap);
uint16_t md_host_local_port(uint64_t h);
void md_host_stop_and_destroy(uint64_t h);

#ifdef __cplusplus
}
#endif
