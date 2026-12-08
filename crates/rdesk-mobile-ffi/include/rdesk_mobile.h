#ifndef RDESK_MOBILE_H
#define RDESK_MOBILE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct RdeskMobileHandle RdeskMobileHandle;

typedef struct RdeskMobileCallbacks {
    void *user_data;
    void (*on_relay_status)(void *user_data, bool online, const char *message);
    void (*on_session_event)(void *user_data, const char *event_json);
    void (*on_video_frame)(
        void *user_data,
        uint32_t monitor_index,
        uint32_t width,
        uint32_t height,
        bool is_keyframe,
        uint64_t timestamp_ms,
        const uint8_t *data,
        size_t len
    );
    void (*on_chat)(void *user_data, const char *sender, const char *text, uint64_t timestamp_ms);
    void (*on_audio)(
        void *user_data,
        uint32_t sample_rate,
        uint16_t channels,
        uint64_t timestamp_ms,
        const uint8_t *pcm_data,
        size_t len
    );
} RdeskMobileCallbacks;

RdeskMobileHandle *rdesk_mobile_create(const char *relay_url, RdeskMobileCallbacks callbacks);
void rdesk_mobile_connect(
    RdeskMobileHandle *handle,
    uint32_t target_id,
    bool unattended,
    const char *password,
    const char *client_name
);
void rdesk_mobile_send_mouse_move(
    RdeskMobileHandle *handle,
    float x_norm,
    float y_norm,
    uint32_t monitor_index
);
void rdesk_mobile_send_mouse_button(
    RdeskMobileHandle *handle,
    uint8_t button,
    bool pressed,
    float x_norm,
    float y_norm,
    uint32_t monitor_index
);
void rdesk_mobile_send_mouse_wheel(RdeskMobileHandle *handle, int32_t delta_x, int32_t delta_y);
void rdesk_mobile_send_key(
    RdeskMobileHandle *handle,
    uint16_t vk,
    uint16_t scan_code,
    bool extended,
    bool pressed
);
void rdesk_mobile_send_unicode_text(RdeskMobileHandle *handle, const char *text);
void rdesk_mobile_send_chat(RdeskMobileHandle *handle, const char *text);
void rdesk_mobile_select_monitor(RdeskMobileHandle *handle, uint32_t monitor_index);
void rdesk_mobile_request_keyframe(RdeskMobileHandle *handle);
void rdesk_mobile_set_audio(RdeskMobileHandle *handle, bool enabled);
void rdesk_mobile_set_blank_screen(RdeskMobileHandle *handle, bool enabled);
void rdesk_mobile_set_block_input(RdeskMobileHandle *handle, bool enabled);
void rdesk_mobile_exec_command(RdeskMobileHandle *handle, uint64_t req_id, const char *command);
void rdesk_mobile_ocr_request(RdeskMobileHandle *handle, uint64_t req_id, uint32_t monitor_index);
void rdesk_mobile_disconnect(RdeskMobileHandle *handle);
void rdesk_mobile_destroy(RdeskMobileHandle *handle);

#ifdef __cplusplus
}
#endif

#endif
