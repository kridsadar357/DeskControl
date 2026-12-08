package com.tardev.deskcontrol

import android.app.AlertDialog
import android.content.Context
import android.graphics.Color
import android.graphics.Typeface
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.Editable
import android.text.InputType
import android.text.TextWatcher
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import org.json.JSONObject
import kotlin.math.abs

class MainActivity : AppCompatActivity(), DeskControlListener, SurfaceHolder.Callback {

    companion object {
        private const val PREFS = "deskcontrol_prefs"
        private const val KEY_RELAY = "relay_url"
        private const val KEY_TARGET = "target_id"
        private const val KEY_PASSWORD = "password"
        private const val KEY_UNATTENDED = "unattended"
        private const val DEFAULT_RELAY = "wss://rdesk-relay.riki-api.online/ws"
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private var nativeHandle: Long = 0L
    private var decoder: H264SurfaceDecoder? = null
    private var surfaceReady = false

    // UI views
    private lateinit var homeScroll: ScrollView
    private lateinit var viewerRoot: FrameLayout
    private lateinit var relayStatusTv: TextView
    private lateinit var targetIdEt: EditText
    private lateinit var passwordEt: EditText
    private lateinit var unattendedCb: CheckBox
    private lateinit var relayUrlEt: EditText
    private lateinit var homeStatusTv: TextView

    private lateinit var surfaceView: SurfaceView
    private lateinit var sessionTitleTv: TextView
    private lateinit var overlayTv: TextView
    private lateinit var modeBtn: Button
    private lateinit var dragBtn: Button
    private lateinit var chatBtn: Button
    private lateinit var hiddenKbdEt: EditText

    // Session state
    private var connected = false
    private var touchpadMode = true
    private var dragLock = false
    private var cursorX = 0.5f
    private var cursorY = 0.5f
    private var activeMonitor = 0
    private val chatHistory = mutableListOf<String>()
    private var unreadChats = 0
    private var chatDialogTv: TextView? = null

    // Touch gesture state
    private var lastTouchX = 0f
    private var lastTouchY = 0f
    private var touchMoved = false
    private var touchStartMs = 0L
    private var lastTapMs = 0L
    private var dragHolding = false
    private var longPressRunnable: Runnable? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.parseColor("#0B0F17"))
        }
        homeScroll = buildHomeView()
        viewerRoot = buildViewerView()
        viewerRoot.visibility = View.GONE

        root.addView(homeScroll, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT
        ))
        root.addView(viewerRoot, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT
        ))
        setContentView(root)

        initNativeClient()
    }

    private fun buildHomeView(): ScrollView {
        val prefs = getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        val dp = resources.displayMetrics.density
        fun px(v: Int) = (v * dp).toInt()

        val layout = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(px(20), px(28), px(20), px(28))
        }

        val title = TextView(this).apply {
            text = "DeskControl"
            textSize = 26f
            setTypeface(null, Typeface.BOLD)
            setTextColor(Color.WHITE)
        }
        val subtitle = TextView(this).apply {
            text = "Native Android · E2E Noise_XX + H.264 MediaCodec"
            textSize = 13f
            setTextColor(Color.parseColor("#94A3B8"))
        }
        relayStatusTv = TextView(this).apply {
            text = "Relay: Connecting..."
            textSize = 13f
            setTextColor(Color.parseColor("#FBBF24"))
            setPadding(0, px(8), 0, px(16))
        }

        fun label(text: String) = TextView(this).apply {
            this.text = text
            textSize = 12f
            setTextColor(Color.parseColor("#94A3B8"))
            setPadding(0, px(10), 0, px(4))
        }

        fun styledEdit(hint: String, initial: String, type: Int): EditText = EditText(this).apply {
            this.hint = hint
            setText(initial)
            inputType = type
            setTextColor(Color.WHITE)
            setHintTextColor(Color.parseColor("#64748B"))
            setBackgroundColor(Color.parseColor("#131924"))
            setPadding(px(14), px(12), px(14), px(12))
        }

        targetIdEt = styledEdit(
            "Remote ID (e.g. 862 602 537)",
            prefs.getString(KEY_TARGET, "") ?: "",
            InputType.TYPE_CLASS_NUMBER
        )
        passwordEt = styledEdit(
            "Password (OTP or Unattended)",
            prefs.getString(KEY_PASSWORD, "") ?: "",
            InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
        )
        unattendedCb = CheckBox(this).apply {
            text = "Unattended Password"
            isChecked = prefs.getBoolean(KEY_UNATTENDED, true)
            setTextColor(Color.WHITE)
        }
        relayUrlEt = styledEdit(
            "Relay WSS URL",
            prefs.getString(KEY_RELAY, DEFAULT_RELAY) ?: DEFAULT_RELAY,
            InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
        )

        val connectBtn = Button(this).apply {
            text = "Connect"
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.parseColor("#2563EB"))
            setPadding(px(16), px(14), px(16), px(14))
            setOnClickListener { onConnectClicked() }
        }

        homeStatusTv = TextView(this).apply {
            text = ""
            textSize = 13f
            setTextColor(Color.parseColor("#F87171"))
            setPadding(0, px(12), 0, 0)
        }

        layout.addView(title)
        layout.addView(subtitle)
        layout.addView(relayStatusTv)
        layout.addView(label("REMOTE DESKTOP ID"))
        layout.addView(targetIdEt)
        layout.addView(label("PASSWORD"))
        layout.addView(passwordEt)
        layout.addView(unattendedCb)
        layout.addView(label("RELAY SERVER"))
        layout.addView(relayUrlEt)
        layout.addView(View(this).apply { minimumHeight = px(14) })
        layout.addView(connectBtn)
        layout.addView(homeStatusTv)

        return ScrollView(this).apply { addView(layout) }
    }

    private fun buildViewerView(): FrameLayout {
        val dp = resources.displayMetrics.density
        fun px(v: Int) = (v * dp).toInt()

        val root = FrameLayout(this)
        surfaceView = SurfaceView(this).apply {
            holder.addCallback(this@MainActivity)
            setOnTouchListener { _, ev -> handleSurfaceTouch(ev) }
        }
        root.addView(surfaceView, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT
        ))

        overlayTv = TextView(this).apply {
            text = "Connecting..."
            textSize = 16f
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.parseColor("#CC0B0F17"))
            gravity = Gravity.CENTER
            setPadding(px(20), px(20), px(20), px(20))
        }
        root.addView(overlayTv, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT
        ))

        // Hidden EditText to capture soft keyboard Thai & English input
        hiddenKbdEt = EditText(this).apply {
            alpha = 0f
            imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI
            inputType = InputType.TYPE_CLASS_TEXT
            addTextChangedListener(object : TextWatcher {
                override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
                override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {}
                override fun afterTextChanged(s: Editable?) {
                    val str = s?.toString() ?: ""
                    if (str.isNotEmpty() && nativeHandle != 0L && connected) {
                        DeskControlNative.nativeUnicodeText(nativeHandle, str)
                        s?.clear()
                    }
                }
            })
            setOnKeyListener { _, keyCode, event ->
                if (event.action == KeyEvent.ACTION_DOWN && nativeHandle != 0L && connected) {
                    val vk = when (keyCode) {
                        KeyEvent.KEYCODE_DEL -> 0x08
                        KeyEvent.KEYCODE_ENTER -> 0x0D
                        KeyEvent.KEYCODE_TAB -> 0x09
                        KeyEvent.KEYCODE_ESCAPE -> 0x1B
                        else -> 0
                    }
                    if (vk != 0) {
                        DeskControlNative.nativeSendKey(nativeHandle, vk, false, true)
                        DeskControlNative.nativeSendKey(nativeHandle, vk, false, false)
                        return@setOnKeyListener true
                    }
                }
                false
            }
        }
        root.addView(hiddenKbdEt, FrameLayout.LayoutParams(1, 1))

        // Top control bar
        val topBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(Color.parseColor("#CC0F172A"))
            setPadding(px(8), px(6), px(8), px(6))
        }

        sessionTitleTv = TextView(this).apply {
            text = "Session"
            textSize = 13f
            setTypeface(null, Typeface.BOLD)
            setTextColor(Color.WHITE)
            setPadding(px(4), 0, px(8), 0)
        }

        fun barBtn(lbl: String, bg: String = "#1E293B", onClick: () -> Unit) = Button(this).apply {
            text = lbl
            textSize = 11f
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.parseColor(bg))
            setPadding(px(8), px(2), px(8), px(2))
            minWidth = 0
            minimumWidth = 0
            minHeight = px(32)
            minimumHeight = px(32)
            setOnClickListener { onClick() }
        }

        modeBtn = barBtn("Touch") {
            touchpadMode = !touchpadMode
            modeBtn.text = if (touchpadMode) "Touch" else "Direct"
        }
        val kbdBtn = barBtn("Kbd") { toggleKeyboard() }
        chatBtn = barBtn("Chat") { showChatDialog() }
        val rClickBtn = barBtn("R-Clk") {
            if (nativeHandle != 0L && connected) {
                DeskControlNative.nativeMouseButton(nativeHandle, 1, true, cursorX, cursorY, activeMonitor)
                DeskControlNative.nativeMouseButton(nativeHandle, 1, false, cursorX, cursorY, activeMonitor)
            }
        }
        dragBtn = barBtn("Drag") {
            dragLock = !dragLock
            dragBtn.setBackgroundColor(Color.parseColor(if (dragLock) "#2563EB" else "#1E293B"))
        }
        val discBtn = barBtn("✕", "#B91C1C") { disconnectSession(null) }

        topBar.addView(sessionTitleTv, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        for (b in listOf(modeBtn, kbdBtn, chatBtn, rClickBtn, dragBtn, discBtn)) {
            val lp = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT)
            lp.marginStart = px(4)
            topBar.addView(b, lp)
        }

        root.addView(topBar, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.WRAP_CONTENT,
            Gravity.TOP
        ))
        return root
    }

    private fun initNativeClient() {
        val relay = relayUrlEt.text.toString().trim().ifEmpty { DEFAULT_RELAY }
        if (nativeHandle != 0L) {
            DeskControlNative.nativeDestroy(nativeHandle)
        }
        nativeHandle = DeskControlNative.nativeCreate(relay, this)
    }

    private fun onConnectClicked() {
        val rawId = targetIdEt.text.toString().replace(Regex("\\D"), "")
        val targetId = rawId.toIntOrNull()
        if (targetId == null || rawId.length < 6) {
            homeStatusTv.text = "Please enter a valid DeskControl ID."
            return
        }
        val pw = passwordEt.text.toString().trim()
        val unattended = unattendedCb.isChecked
        val relay = relayUrlEt.text.toString().trim().ifEmpty { DEFAULT_RELAY }

        val prefs = getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        if (prefs.getString(KEY_RELAY, DEFAULT_RELAY) != relay) {
            prefs.edit().putString(KEY_RELAY, relay).apply()
            initNativeClient()
        }
        prefs.edit()
            .putString(KEY_TARGET, rawId)
            .putString(KEY_PASSWORD, pw)
            .putBoolean(KEY_UNATTENDED, unattended)
            .apply()

        homeStatusTv.text = ""
        chatHistory.clear()
        unreadChats = 0
        chatBtn.text = "Chat"
        connected = false
        overlayTv.text = "Connecting to $rawId..."
        overlayTv.visibility = View.VISIBLE
        homeScroll.visibility = View.GONE
        viewerRoot.visibility = View.VISIBLE

        DeskControlNative.nativeConnect(nativeHandle, targetId, unattended, pw, android.os.Build.MODEL)
    }

    private fun disconnectSession(reason: String?) {
        if (nativeHandle != 0L) {
            DeskControlNative.nativeDisconnect(nativeHandle)
        }
        connected = false
        decoder?.release()
        decoder = null
        hideKeyboard()
        viewerRoot.visibility = View.GONE
        homeScroll.visibility = View.VISIBLE
        if (!reason.isNullOrBlank()) {
            homeStatusTv.text = reason
        }
    }

    private fun toggleKeyboard() {
        val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
        if (hiddenKbdEt.hasFocus()) {
            hideKeyboard()
        } else {
            hiddenKbdEt.requestFocus()
            imm.showSoftInput(hiddenKbdEt, InputMethodManager.SHOW_IMPLICIT)
        }
    }

    private fun hideKeyboard() {
        val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
        imm.hideSoftInputFromWindow(hiddenKbdEt.windowToken, 0)
        hiddenKbdEt.clearFocus()
    }

    private fun showChatDialog() {
        unreadChats = 0
        chatBtn.text = "Chat"
        val dp = resources.displayMetrics.density
        val pad = (16 * dp).toInt()

        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, pad, pad, pad)
        }
        val tv = TextView(this).apply {
            text = if (chatHistory.isEmpty()) "No messages yet." else chatHistory.joinToString("\n\n")
            textSize = 14f
        }
        chatDialogTv = tv
        val scroll = ScrollView(this).apply {
            addView(tv)
        }
        val input = EditText(this).apply {
            hint = "Type a message..."
        }
        box.addView(scroll, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, (220 * dp).toInt()))
        box.addView(input)

        AlertDialog.Builder(this)
            .setTitle("Session Chat")
            .setView(box)
            .setPositiveButton("Send") { _, _ ->
                val txt = input.text.toString().trim()
                if (txt.isNotEmpty() && nativeHandle != 0L && connected) {
                    chatHistory.add("You: $txt")
                    DeskControlNative.nativeSendChat(nativeHandle, txt)
                }
                chatDialogTv = null
            }
            .setNegativeButton("Close") { _, _ -> chatDialogTv = null }
            .setOnDismissListener { chatDialogTv = null }
            .show()
    }

    private fun handleSurfaceTouch(ev: MotionEvent): Boolean {
        if (!connected || nativeHandle == 0L) return false
        val w = surfaceView.width.coerceAtLeast(1).toFloat()
        val h = surfaceView.height.coerceAtLeast(1).toFloat()

        when (ev.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                if (hiddenKbdEt.hasFocus()) hideKeyboard()
                touchMoved = false
                touchStartMs = System.currentTimeMillis()
                lastTouchX = ev.x
                lastTouchY = ev.y
                longPressRunnable?.let { mainHandler.removeCallbacks(it) }

                val now = System.currentTimeMillis()
                if (dragLock || now - lastTapMs < 280L) {
                    dragHolding = true
                    if (!touchpadMode) {
                        cursorX = (ev.x / w).coerceIn(0f, 1f)
                        cursorY = (ev.y / h).coerceIn(0f, 1f)
                        DeskControlNative.nativeMouseMove(nativeHandle, cursorX, cursorY, activeMonitor)
                    }
                    DeskControlNative.nativeMouseButton(nativeHandle, 0, true, cursorX, cursorY, activeMonitor)
                } else {
                    val r = Runnable {
                        if (!touchMoved && !dragHolding) {
                            touchMoved = true
                            DeskControlNative.nativeMouseButton(nativeHandle, 1, true, cursorX, cursorY, activeMonitor)
                            DeskControlNative.nativeMouseButton(nativeHandle, 1, false, cursorX, cursorY, activeMonitor)
                        }
                    }
                    longPressRunnable = r
                    mainHandler.postDelayed(r, 480L)
                }
            }
            MotionEvent.ACTION_MOVE -> {
                if (ev.pointerCount == 2) {
                    longPressRunnable?.let { mainHandler.removeCallbacks(it) }
                    val dy = ev.y - lastTouchY
                    if (abs(dy) > 4f) {
                        touchMoved = true
                        DeskControlNative.nativeMouseWheel(nativeHandle, 0, (dy * 1.5f).toInt())
                        lastTouchY = ev.y
                    }
                } else if (ev.pointerCount == 1) {
                    val dx = ev.x - lastTouchX
                    val dy = ev.y - lastTouchY
                    if (abs(dx) > 3f || abs(dy) > 3f) {
                        touchMoved = true
                        longPressRunnable?.let { mainHandler.removeCallbacks(it) }
                    }
                    lastTouchX = ev.x
                    lastTouchY = ev.y
                    if (touchpadMode) {
                        cursorX = (cursorX + (dx / w) * 1.35f).coerceIn(0f, 1f)
                        cursorY = (cursorY + (dy / h) * 1.35f).coerceIn(0f, 1f)
                    } else {
                        cursorX = (ev.x / w).coerceIn(0f, 1f)
                        cursorY = (ev.y / h).coerceIn(0f, 1f)
                    }
                    DeskControlNative.nativeMouseMove(nativeHandle, cursorX, cursorY, activeMonitor)
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                longPressRunnable?.let { mainHandler.removeCallbacks(it) }
                if (dragHolding) {
                    dragHolding = false
                    DeskControlNative.nativeMouseButton(nativeHandle, 0, false, cursorX, cursorY, activeMonitor)
                } else if (!touchMoved && System.currentTimeMillis() - touchStartMs < 300L) {
                    if (!touchpadMode) {
                        cursorX = (ev.x / w).coerceIn(0f, 1f)
                        cursorY = (ev.y / h).coerceIn(0f, 1f)
                    }
                    DeskControlNative.nativeMouseButton(nativeHandle, 0, true, cursorX, cursorY, activeMonitor)
                    DeskControlNative.nativeMouseButton(nativeHandle, 0, false, cursorX, cursorY, activeMonitor)
                    lastTapMs = System.currentTimeMillis()
                }
            }
        }
        return true
    }

    // ---------------- DeskControlListener (called from Rust threads) ----------------

    override fun onRelayStatus(online: Boolean, message: String) {
        mainHandler.post {
            relayStatusTv.text = if (online) "Relay: Online" else "Relay: $message"
            relayStatusTv.setTextColor(Color.parseColor(if (online) "#4ADE80" else "#FBBF24"))
        }
    }

    override fun onSessionEvent(eventJson: String) {
        mainHandler.post {
            try {
                val obj = JSONObject(eventJson)
                when (obj.optString("type")) {
                    "Connecting" -> {
                        overlayTv.text = obj.optString("stage", "Connecting...")
                        overlayTv.visibility = View.VISIBLE
                    }
                    "WaitingConsent" -> {
                        val sas = obj.optString("sas", "")
                        overlayTv.text = "Waiting for host user to Accept...\nSAS: $sas"
                        overlayTv.visibility = View.VISIBLE
                    }
                    "Connected" -> {
                        connected = true
                        val host = obj.optString("host_name", "Remote PC")
                        val sas = obj.optString("sas", "")
                        sessionTitleTv.text = "$host · $sas"
                        overlayTv.text = "Waiting for video frame..."
                        if (nativeHandle != 0L) {
                            DeskControlNative.nativeRequestKeyframe(nativeHandle)
                        }
                    }
                    "Disconnected" -> {
                        disconnectSession(obj.optString("reason", "Disconnected"))
                    }
                }
            } catch (_: Throwable) {}
        }
    }

    override fun onVideoFrame(
        monitorIndex: Int,
        width: Int,
        height: Int,
        isKeyframe: Boolean,
        timestampMs: Long,
        data: ByteArray
    ) {
        if (!surfaceReady || monitorIndex != activeMonitor) return
        val dec = decoder ?: return
        try {
            dec.decodeAnnexB(width, height, isKeyframe, timestampMs, data)
            if (overlayTv.visibility == View.VISIBLE) {
                mainHandler.post { overlayTv.visibility = View.GONE }
            }
        } catch (_: Throwable) {}
    }

    override fun onChat(sender: String, text: String, timestampMs: Long) {
        mainHandler.post {
            chatHistory.add("$sender: $text")
            if (chatDialogTv != null) {
                chatDialogTv?.text = chatHistory.joinToString("\n\n")
            } else {
                unreadChats++
                chatBtn.text = "Chat($unreadChats)"
            }
        }
    }

    // ---------------- SurfaceHolder.Callback ----------------

    override fun surfaceCreated(holder: SurfaceHolder) {
        surfaceReady = true
        decoder = H264SurfaceDecoder(holder.surface)
        if (nativeHandle != 0L && connected) {
            DeskControlNative.nativeRequestKeyframe(nativeHandle)
        }
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {}

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        surfaceReady = false
        decoder?.release()
        decoder = null
    }

    override fun onDestroy() {
        super.onDestroy()
        if (nativeHandle != 0L) {
            DeskControlNative.nativeDisconnect(nativeHandle)
            DeskControlNative.nativeDestroy(nativeHandle)
            nativeHandle = 0L
        }
    }
}
