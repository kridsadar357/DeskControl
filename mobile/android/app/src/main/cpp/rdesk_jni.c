#include <jni.h>
#include <stdlib.h>
#include <string.h>
#include "rdesk_mobile.h"

typedef struct {
    JavaVM *jvm;
    jobject callback_obj;
    jmethodID on_relay_status;
    jmethodID on_session_event;
    jmethodID on_video_frame;
    jmethodID on_chat;
    jmethodID on_audio;
} JniBridgeCtx;

static JNIEnv *attach_env(JavaVM *jvm, int *did_attach) {
    JNIEnv *env = NULL;
    *did_attach = 0;
    if ((*jvm)->GetEnv(jvm, (void **)&env, JNI_VERSION_1_6) == JNI_EDETACHED) {
        if ((*jvm)->AttachCurrentThread(jvm, &env, NULL) == JNI_OK) {
            *did_attach = 1;
        }
    }
    return env;
}

static void cb_relay_status(void *ud, bool online, const char *msg) {
    JniBridgeCtx *ctx = (JniBridgeCtx *)ud;
    int det = 0;
    JNIEnv *env = attach_env(ctx->jvm, &det);
    if (!env) return;
    jstring jmsg = (*env)->NewStringUTF(env, msg ? msg : "");
    (*env)->CallVoidMethod(env, ctx->callback_obj, ctx->on_relay_status, (jboolean)online, jmsg);
    (*env)->DeleteLocalRef(env, jmsg);
    if (det) (*ctx->jvm)->DetachCurrentThread(ctx->jvm);
}

static void cb_session_event(void *ud, const char *json) {
    JniBridgeCtx *ctx = (JniBridgeCtx *)ud;
    int det = 0;
    JNIEnv *env = attach_env(ctx->jvm, &det);
    if (!env) return;
    jstring jjson = (*env)->NewStringUTF(env, json ? json : "{}");
    (*env)->CallVoidMethod(env, ctx->callback_obj, ctx->on_session_event, jjson);
    (*env)->DeleteLocalRef(env, jjson);
    if (det) (*ctx->jvm)->DetachCurrentThread(ctx->jvm);
}

static void cb_video_frame(
    void *ud, uint32_t mon, uint32_t w, uint32_t h, bool kf, uint64_t ts,
    const uint8_t *data, size_t len
) {
    JniBridgeCtx *ctx = (JniBridgeCtx *)ud;
    int det = 0;
    JNIEnv *env = attach_env(ctx->jvm, &det);
    if (!env) return;
    jbyteArray arr = (*env)->NewByteArray(env, (jsize)len);
    if (arr) {
        (*env)->SetByteArrayRegion(env, arr, 0, (jsize)len, (const jbyte *)data);
        (*env)->CallVoidMethod(
            env, ctx->callback_obj, ctx->on_video_frame,
            (jint)mon, (jint)w, (jint)h, (jboolean)kf, (jlong)ts, arr
        );
        (*env)->DeleteLocalRef(env, arr);
    }
    if (det) (*ctx->jvm)->DetachCurrentThread(ctx->jvm);
}

static void cb_chat(void *ud, const char *sender, const char *text, uint64_t ts) {
    JniBridgeCtx *ctx = (JniBridgeCtx *)ud;
    int det = 0;
    JNIEnv *env = attach_env(ctx->jvm, &det);
    if (!env) return;
    jstring js = (*env)->NewStringUTF(env, sender ? sender : "");
    jstring jt = (*env)->NewStringUTF(env, text ? text : "");
    (*env)->CallVoidMethod(env, ctx->callback_obj, ctx->on_chat, js, jt, (jlong)ts);
    (*env)->DeleteLocalRef(env, js);
    (*env)->DeleteLocalRef(env, jt);
    if (det) (*ctx->jvm)->DetachCurrentThread(ctx->jvm);
}

static void cb_audio(
    void *ud, uint32_t sample_rate, uint16_t channels, uint64_t ts,
    const uint8_t *pcm, size_t len
) {
    JniBridgeCtx *ctx = (JniBridgeCtx *)ud;
    int det = 0;
    JNIEnv *env = attach_env(ctx->jvm, &det);
    if (!env) return;
    jbyteArray arr = (*env)->NewByteArray(env, (jsize)len);
    if (arr) {
        (*env)->SetByteArrayRegion(env, arr, 0, (jsize)len, (const jbyte *)pcm);
        (*env)->CallVoidMethod(
            env, ctx->callback_obj, ctx->on_audio,
            (jint)sample_rate, (jint)channels, (jlong)ts, arr
        );
        (*env)->DeleteLocalRef(env, arr);
    }
    if (det) (*ctx->jvm)->DetachCurrentThread(ctx->jvm);
}

JNIEXPORT jlong JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeCreate(
    JNIEnv *env, jclass clazz, jstring relay_url, jobject callback_obj
) {
    (void)clazz;
    JniBridgeCtx *ctx = (JniBridgeCtx *)calloc(1, sizeof(JniBridgeCtx));
    (*env)->GetJavaVM(env, &ctx->jvm);
    ctx->callback_obj = (*env)->NewGlobalRef(env, callback_obj);
    jclass cb_cls = (*env)->GetObjectClass(env, callback_obj);
    ctx->on_relay_status = (*env)->GetMethodID(env, cb_cls, "onRelayStatus", "(ZLjava/lang/String;)V");
    ctx->on_session_event = (*env)->GetMethodID(env, cb_cls, "onSessionEvent", "(Ljava/lang/String;)V");
    ctx->on_video_frame = (*env)->GetMethodID(env, cb_cls, "onVideoFrame", "(IIIZJ[B)V");
    ctx->on_chat = (*env)->GetMethodID(env, cb_cls, "onChat", "(Ljava/lang/String;Ljava/lang/String;J)V");
    ctx->on_audio = (*env)->GetMethodID(env, cb_cls, "onAudio", "(IIJ[B)V");

    const char *url_c = (*env)->GetStringUTFChars(env, relay_url, NULL);
    RdeskMobileCallbacks cbs = {
        .user_data = ctx,
        .on_relay_status = cb_relay_status,
        .on_session_event = cb_session_event,
        .on_video_frame = cb_video_frame,
        .on_chat = cb_chat,
        .on_audio = cb_audio,
    };
    RdeskMobileHandle *h = rdesk_mobile_create(url_c, cbs);
    (*env)->ReleaseStringUTFChars(env, relay_url, url_c);
    return (jlong)(uintptr_t)h;
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeConnect(
    JNIEnv *env, jclass clazz, jlong handle, jint target_id, jboolean unattended, jstring pw, jstring cname
) {
    (void)clazz;
    const char *pw_c = pw ? (*env)->GetStringUTFChars(env, pw, NULL) : "";
    const char *cn_c = cname ? (*env)->GetStringUTFChars(env, cname, NULL) : "Android";
    rdesk_mobile_connect((RdeskMobileHandle *)(uintptr_t)handle, (uint32_t)target_id, unattended, pw_c, cn_c);
    if (pw) (*env)->ReleaseStringUTFChars(env, pw, pw_c);
    if (cname) (*env)->ReleaseStringUTFChars(env, cname, cn_c);
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeMouseMove(
    JNIEnv *env, jclass clazz, jlong handle, jfloat x, jfloat y, jint mon
) {
    (void)env; (void)clazz;
    rdesk_mobile_send_mouse_move((RdeskMobileHandle *)(uintptr_t)handle, x, y, (uint32_t)mon);
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeMouseButton(
    JNIEnv *env, jclass clazz, jlong handle, jint btn, jboolean pressed, jfloat x, jfloat y, jint mon
) {
    (void)env; (void)clazz;
    rdesk_mobile_send_mouse_button((RdeskMobileHandle *)(uintptr_t)handle, (uint8_t)btn, pressed, x, y, (uint32_t)mon);
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeUnicodeText(
    JNIEnv *env, jclass clazz, jlong handle, jstring text
) {
    (void)clazz;
    const char *t_c = (*env)->GetStringUTFChars(env, text, NULL);
    rdesk_mobile_send_unicode_text((RdeskMobileHandle *)(uintptr_t)handle, t_c);
    (*env)->ReleaseStringUTFChars(env, text, t_c);
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeSendKey(
    JNIEnv *env, jclass clazz, jlong handle, jint vk, jboolean ext, jboolean pressed
) {
    (void)env; (void)clazz;
    rdesk_mobile_send_key((RdeskMobileHandle *)(uintptr_t)handle, (uint16_t)vk, 0, ext, pressed);
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeDisconnect(JNIEnv *env, jclass clazz, jlong handle) {
    (void)env; (void)clazz;
    rdesk_mobile_disconnect((RdeskMobileHandle *)(uintptr_t)handle);
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeMouseWheel(
    JNIEnv *env, jclass clazz, jlong handle, jint dx, jint dy
) {
    (void)env; (void)clazz;
    rdesk_mobile_send_mouse_wheel((RdeskMobileHandle *)(uintptr_t)handle, (int32_t)dx, (int32_t)dy);
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeSendChat(
    JNIEnv *env, jclass clazz, jlong handle, jstring text
) {
    (void)clazz;
    const char *t_c = (*env)->GetStringUTFChars(env, text, NULL);
    rdesk_mobile_send_chat((RdeskMobileHandle *)(uintptr_t)handle, t_c);
    (*env)->ReleaseStringUTFChars(env, text, t_c);
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeSelectMonitor(
    JNIEnv *env, jclass clazz, jlong handle, jint monitor_index
) {
    (void)env; (void)clazz;
    rdesk_mobile_select_monitor((RdeskMobileHandle *)(uintptr_t)handle, (uint32_t)monitor_index);
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeRequestKeyframe(JNIEnv *env, jclass clazz, jlong handle) {
    (void)env; (void)clazz;
    rdesk_mobile_request_keyframe((RdeskMobileHandle *)(uintptr_t)handle);
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeDestroy(JNIEnv *env, jclass clazz, jlong handle) {
    (void)env; (void)clazz;
    rdesk_mobile_destroy((RdeskMobileHandle *)(uintptr_t)handle);
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeSetAudio(JNIEnv *env, jclass clazz, jlong handle, jboolean enabled) {
    (void)env; (void)clazz;
    rdesk_mobile_set_audio((RdeskMobileHandle *)(uintptr_t)handle, enabled);
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeSetBlankScreen(JNIEnv *env, jclass clazz, jlong handle, jboolean enabled) {
    (void)env; (void)clazz;
    rdesk_mobile_set_blank_screen((RdeskMobileHandle *)(uintptr_t)handle, enabled);
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeSetBlockInput(JNIEnv *env, jclass clazz, jlong handle, jboolean enabled) {
    (void)env; (void)clazz;
    rdesk_mobile_set_block_input((RdeskMobileHandle *)(uintptr_t)handle, enabled);
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeExecCommand(
    JNIEnv *env, jclass clazz, jlong handle, jlong req_id, jstring command
) {
    (void)clazz;
    const char *c_str = (*env)->GetStringUTFChars(env, command, NULL);
    rdesk_mobile_exec_command((RdeskMobileHandle *)(uintptr_t)handle, (uint64_t)req_id, c_str);
    (*env)->ReleaseStringUTFChars(env, command, c_str);
}

JNIEXPORT void JNICALL
Java_com_tardev_deskcontrol_DeskControlNative_nativeOcrRequest(
    JNIEnv *env, jclass clazz, jlong handle, jlong req_id, jint monitor_index
) {
    (void)env; (void)clazz;
    rdesk_mobile_ocr_request((RdeskMobileHandle *)(uintptr_t)handle, (uint64_t)req_id, (uint32_t)monitor_index);
}
