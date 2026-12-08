package com.tardev.deskcontrol

interface DeskControlListener {
    fun onRelayStatus(online: Boolean, message: String)
    fun onSessionEvent(eventJson: String)
    fun onVideoFrame(monitorIndex: Int, width: Int, height: Int, isKeyframe: Boolean, timestampMs: Long, data: ByteArray)
    fun onChat(sender: String, text: String, timestampMs: Long)
}

object DeskControlNative {
    init {
        System.loadLibrary("rdesk_mobile_ffi")
        System.loadLibrary("rdesk_jni")
    }

    @JvmStatic external fun nativeCreate(relayUrl: String, listener: DeskControlListener): Long
    @JvmStatic external fun nativeConnect(handle: Long, targetId: Int, unattended: Boolean, password: String, clientName: String)
    @JvmStatic external fun nativeMouseMove(handle: Long, xNorm: Float, yNorm: Float, monitorIndex: Int)
    @JvmStatic external fun nativeMouseButton(handle: Long, button: Int, pressed: Boolean, xNorm: Float, yNorm: Float, monitorIndex: Int)
    @JvmStatic external fun nativeUnicodeText(handle: Long, text: String)
    @JvmStatic external fun nativeSendKey(handle: Long, vk: Int, extended: Boolean, pressed: Boolean)
    @JvmStatic external fun nativeMouseWheel(handle: Long, deltaX: Int, deltaY: Int)
    @JvmStatic external fun nativeSendChat(handle: Long, text: String)
    @JvmStatic external fun nativeSelectMonitor(handle: Long, monitorIndex: Int)
    @JvmStatic external fun nativeRequestKeyframe(handle: Long)
    @JvmStatic external fun nativeDisconnect(handle: Long)
    @JvmStatic external fun nativeDestroy(handle: Long)
}
