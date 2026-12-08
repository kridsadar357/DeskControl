package com.tardev.deskcontrol

import android.app.AlertDialog
import android.app.PictureInPictureParams
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.net.Uri
import android.graphics.Color
import android.graphics.Typeface
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.Editable
import android.text.InputType
import android.text.TextWatcher
import android.util.Rational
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
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import org.json.JSONObject
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.HttpURLConnection
import java.net.InetAddress
import java.net.URL
import kotlin.math.abs

class MainActivity : AppCompatActivity(), DeskControlListener, SurfaceHolder.Callback {

    companion object {
        private const val PREFS = "deskcontrol_prefs"
        private const val KEY_RELAY = "relay_url"
        private const val KEY_TARGET = "target_id"
        private const val KEY_PASSWORD = "password"
        private const val KEY_UNATTENDED = "unattended"
        private const val KEY_MAC = "wol_mac"
        private const val KEY_ACC_TOKEN = "acc_token"
        private const val KEY_ACC_USER = "acc_user"
        private const val APP_VERSION = "0.1.0"
        private const val DEFAULT_RELAY = "wss://rdesk-relay.riki-api.online/ws"
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private var nativeHandle: Long = 0L
    private var decoder: H264SurfaceDecoder? = null
    private var surfaceReady = false
    private var audioTrack: AudioTrack? = null
    private var audioTrackRate = 0
    private var audioTrackChannels = 0

    // UI views
    private lateinit var homeScroll: ScrollView
    private lateinit var viewerRoot: FrameLayout
    private lateinit var topBar: LinearLayout
    private lateinit var macroScroll: HorizontalScrollView
    private lateinit var relayStatusTv: TextView
    private lateinit var targetIdEt: EditText
    private lateinit var passwordEt: EditText
    private lateinit var totpEt: EditText
    private lateinit var unattendedCb: CheckBox
    private lateinit var relayUrlEt: EditText
    private lateinit var wolMacEt: EditText
    private lateinit var homeStatusTv: TextView
    private lateinit var accountBtn: Button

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
    private var audioEnabled = false
    private var blankScreen = false
    private var blockInput = false
    private var cursorX = 0.5f
    private var cursorY = 0.5f
    private var activeMonitor = 0
    private var monitorCount = 1
    private var nextToolReqId = 1L
    private var pendingSharedText: String? = null
    private val chatHistory = mutableListOf<String>()
    private var unreadChats = 0
    private var chatDialogTv: TextView? = null
    private var toolResultTv: TextView? = null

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
        handleShareIntent(intent)
        checkAppUpdate()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleShareIntent(intent)
    }

    private fun handleShareIntent(intent: Intent?) {
        if (intent?.action == Intent.ACTION_SEND && intent.type == "text/plain") {
            val shared = intent.getStringExtra(Intent.EXTRA_TEXT)?.trim()
            if (!shared.isNullOrEmpty()) {
                if (connected && nativeHandle != 0L) {
                    DeskControlNative.nativeUnicodeText(nativeHandle, shared)
                    Toast.makeText(this, "Sent shared text to remote PC", Toast.LENGTH_SHORT).show()
                } else {
                    pendingSharedText = shared
                    homeStatusTv.setTextColor(Color.parseColor("#93C5FD"))
                    homeStatusTv.text = "Shared text ready — connect to a PC to send it."
                }
            }
        }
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
        totpEt = styledEdit(
            "2FA Code (6 digits, if enabled)",
            "",
            InputType.TYPE_CLASS_NUMBER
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
        wolMacEt = styledEdit(
            "Optional LAN MAC (e.g. AA:BB:CC:DD:EE:FF)",
            prefs.getString(KEY_MAC, "") ?: "",
            InputType.TYPE_CLASS_TEXT
        )

        val btnRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            setPadding(0, px(14), 0, 0)
        }
        val connectBtn = Button(this).apply {
            text = "Connect"
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.parseColor("#2563EB"))
            setPadding(px(16), px(14), px(16), px(14))
            setOnClickListener { onConnectClicked() }
        }
        val wolBtn = Button(this).apply {
            text = "Wake"
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.parseColor("#1E293B"))
            setPadding(px(12), px(14), px(12), px(14))
            setOnClickListener { sendWolFromPhone() }
        }
        val accUser = prefs.getString(KEY_ACC_USER, null)
        accountBtn = Button(this).apply {
            text = if (accUser.isNullOrBlank()) "Account" else "@$accUser"
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.parseColor("#1E293B"))
            setPadding(px(12), px(14), px(12), px(14))
            setOnClickListener { showAccountDialog() }
        }
        btnRow.addView(connectBtn, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        btnRow.addView(wolBtn, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            marginStart = px(6)
        })
        btnRow.addView(accountBtn, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            marginStart = px(6)
        })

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
        layout.addView(label("2FA AUTHENTICATOR CODE (OPTIONAL)"))
        layout.addView(totpEt)
        layout.addView(unattendedCb)
        layout.addView(label("RELAY SERVER"))
        layout.addView(relayUrlEt)
        layout.addView(label("WAKE-ON-LAN MAC (SAME WIFI LAN)"))
        layout.addView(wolMacEt)
        layout.addView(btnRow)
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

        topBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(Color.parseColor("#CC0F172A"))
            setPadding(px(8), px(6), px(8), px(6))
        }

        sessionTitleTv = TextView(this).apply {
            text = "Session"
            textSize = 12f
            setTypeface(null, Typeface.BOLD)
            setTextColor(Color.WHITE)
            setPadding(px(4), 0, px(6), 0)
        }

        modeBtn = barBtn("Touch") {
            touchpadMode = !touchpadMode
            modeBtn.text = if (touchpadMode) "Touch" else "Direct"
        }
        val kbdBtn = barBtn("Kbd") { toggleKeyboard() }
        chatBtn = barBtn("Chat") { showChatDialog() }
        val macroToggleBtn = barBtn("⌘") {
            macroScroll.visibility = if (macroScroll.visibility == View.VISIBLE) View.GONE else View.VISIBLE
        }
        val toolsBtn = barBtn("Tools") { showToolsDialog() }
        val discBtn = barBtn("✕", "#B91C1C") { disconnectSession(null) }

        topBar.addView(sessionTitleTv, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        for (b in listOf(modeBtn, kbdBtn, chatBtn, macroToggleBtn, toolsBtn, discBtn)) {
            val lp = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT)
            lp.marginStart = px(4)
            topBar.addView(b, lp)
        }
        root.addView(topBar, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.WRAP_CONTENT,
            Gravity.TOP
        ))

        // Collapsible Bottom Macro & Quick Keys Bar
        val macroRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            setBackgroundColor(Color.parseColor("#CC0F172A"))
            setPadding(px(8), px(6), px(8), px(6))
        }
        dragBtn = barBtn("Drag") {
            dragLock = !dragLock
            dragBtn.setBackgroundColor(Color.parseColor(if (dragLock) "#2563EB" else "#1E293B"))
        }
        val macroButtons = listOf(
            dragBtn,
            barBtn("R-Clk") {
                if (nativeHandle != 0L && connected) {
                    DeskControlNative.nativeMouseButton(nativeHandle, 1, true, cursorX, cursorY, activeMonitor)
                    DeskControlNative.nativeMouseButton(nativeHandle, 1, false, cursorX, cursorY, activeMonitor)
                }
            },
            barBtn("Ctrl+C") { sendCombo(listOf(0x11 to false, 0x43 to false)) },
            barBtn("Ctrl+V") { sendCombo(listOf(0x11 to false, 0x56 to false)) },
            barBtn("Alt+Tab") { sendCombo(listOf(0x12 to false, 0x09 to false)) },
            barBtn("Win+D") { sendCombo(listOf(0x5B to true, 0x44 to false)) },
            barBtn("TaskMgr") { sendCombo(listOf(0x11 to false, 0x10 to false, 0x1B to false)) },
            barBtn("Win") { sendCombo(listOf(0x5B to true)) },
            barBtn("Esc") { sendCombo(listOf(0x1B to false)) }
        )
        for (b in macroButtons) {
            val lp = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT)
            lp.marginEnd = px(6)
            macroRow.addView(b, lp)
        }
        macroScroll = HorizontalScrollView(this).apply {
            isHorizontalScrollBarEnabled = false
            visibility = View.GONE
            addView(macroRow)
        }
        root.addView(macroScroll, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.WRAP_CONTENT,
            Gravity.BOTTOM
        ))

        return root
    }

    private fun sendCombo(keys: List<Pair<Int, Boolean>>) {
        if (!connected || nativeHandle == 0L) return
        for ((vk, ext) in keys) {
            DeskControlNative.nativeSendKey(nativeHandle, vk, ext, true)
        }
        for ((vk, ext) in keys.asReversed()) {
            DeskControlNative.nativeSendKey(nativeHandle, vk, ext, false)
        }
    }

    private fun sendWolFromPhone() {
        val macRaw = wolMacEt.text.toString().trim()
        getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().putString(KEY_MAC, macRaw).apply()
        val hex = macRaw.replace(Regex("[^0-9A-Fa-f]"), "")
        if (hex.length != 12) {
            homeStatusTv.setTextColor(Color.parseColor("#F87171"))
            homeStatusTv.text = "Invalid MAC address (expected 12 hex digits)."
            return
        }
        val macBytes = ByteArray(6) { i -> hex.substring(i * 2, i * 2 + 2).toInt(16).toByte() }
        val packet = ByteArray(102)
        for (i in 0 until 6) packet[i] = 0xFF.toByte()
        for (i in 1..16) System.arraycopy(macBytes, 0, packet, i * 6, 6)

        Thread {
            try {
                DatagramSocket().use { sock ->
                    sock.broadcast = true
                    val addr = InetAddress.getByName("255.255.255.255")
                    sock.send(DatagramPacket(packet, packet.size, addr, 9))
                }
                mainHandler.post {
                    homeStatusTv.setTextColor(Color.parseColor("#4ADE80"))
                    homeStatusTv.text = "Sent Wake-on-LAN packet to $macRaw"
                }
            } catch (e: Throwable) {
                mainHandler.post {
                    homeStatusTv.setTextColor(Color.parseColor("#F87171"))
                    homeStatusTv.text = "WoL failed: ${e.message}"
                }
            }
        }.start()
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
            homeStatusTv.setTextColor(Color.parseColor("#F87171"))
            homeStatusTv.text = "Please enter a valid DeskControl ID."
            return
        }
        val pwRaw = passwordEt.text.toString().trim()
        val totp = totpEt.text.toString().trim()
        val pwToSend = if (totp.isNotEmpty() && !pwRaw.contains("|")) "$pwRaw|$totp" else pwRaw
        val unattended = unattendedCb.isChecked
        val relay = relayUrlEt.text.toString().trim().ifEmpty { DEFAULT_RELAY }
        val mac = wolMacEt.text.toString().trim()

        val prefs = getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        if (prefs.getString(KEY_RELAY, DEFAULT_RELAY) != relay) {
            prefs.edit().putString(KEY_RELAY, relay).apply()
            initNativeClient()
        }
        prefs.edit()
            .putString(KEY_TARGET, rawId)
            .putString(KEY_PASSWORD, pwRaw)
            .putBoolean(KEY_UNATTENDED, unattended)
            .putString(KEY_MAC, mac)
            .apply()

        homeStatusTv.text = ""
        chatHistory.clear()
        unreadChats = 0
        chatBtn.text = "Chat"
        connected = false
        audioEnabled = false
        blankScreen = false
        blockInput = false
        overlayTv.text = "Connecting to $rawId..."
        overlayTv.visibility = View.VISIBLE
        homeScroll.visibility = View.GONE
        viewerRoot.visibility = View.VISIBLE

        DeskControlNative.nativeConnect(nativeHandle, targetId, unattended, pwToSend, Build.MODEL)
    }

    private fun disconnectSession(reason: String?) {
        if (nativeHandle != 0L) {
            DeskControlNative.nativeDisconnect(nativeHandle)
        }
        connected = false
        decoder?.release()
        decoder = null
        releaseAudioTrack()
        hideKeyboard()
        viewerRoot.visibility = View.GONE
        homeScroll.visibility = View.VISIBLE
        if (!reason.isNullOrBlank()) {
            homeStatusTv.setTextColor(Color.parseColor("#F87171"))
            homeStatusTv.text = reason
        }
    }

    private fun releaseAudioTrack() {
        try {
            audioTrack?.stop()
            audioTrack?.release()
        } catch (_: Throwable) {}
        audioTrack = null
        audioTrackRate = 0
        audioTrackChannels = 0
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

    private fun showToolsDialog() {
        val items = arrayOf(
            "Host Audio: ${if (audioEnabled) "ON" else "OFF"}",
            "Privacy Blank Screen: ${if (blankScreen) "ON" else "OFF"}",
            "Block Host Input: ${if (blockInput) "ON" else "OFF"}",
            "Switch Monitor (Current: ${activeMonitor + 1}/$monitorCount)",
            "⚡ Quick Command (PowerShell)",
            "🔤 Screen OCR (Copy Text)",
            "Picture-in-Picture (PiP)",
            "Send Ctrl+Alt+Del"
        )
        AlertDialog.Builder(this)
            .setTitle("Session Tools")
            .setItems(items) { _, which ->
                if (!connected || nativeHandle == 0L) return@setItems
                when (which) {
                    0 -> {
                        audioEnabled = !audioEnabled
                        DeskControlNative.nativeSetAudio(nativeHandle, audioEnabled)
                        if (!audioEnabled) releaseAudioTrack()
                    }
                    1 -> {
                        blankScreen = !blankScreen
                        DeskControlNative.nativeSetBlankScreen(nativeHandle, blankScreen)
                    }
                    2 -> {
                        blockInput = !blockInput
                        DeskControlNative.nativeSetBlockInput(nativeHandle, blockInput)
                    }
                    3 -> {
                        activeMonitor = (activeMonitor + 1) % monitorCount.coerceAtLeast(1)
                        DeskControlNative.nativeSelectMonitor(nativeHandle, activeMonitor)
                        Toast.makeText(this, "Switched to Monitor ${activeMonitor + 1}", Toast.LENGTH_SHORT).show()
                    }
                    4 -> showQuickCommandDialog()
                    5 -> {
                        showToolResultDialog("Screen OCR", "Running Windows OCR...")
                        DeskControlNative.nativeOcrRequest(nativeHandle, nextToolReqId++, activeMonitor)
                    }
                    6 -> {
                        val params = PictureInPictureParams.Builder()
                            .setAspectRatio(Rational(16, 9))
                            .build()
                        enterPictureInPictureMode(params)
                    }
                    7 -> {
                        // Send Ctrl+Alt+Del shortcut via SendCtrlAltDel or combo
                        sendCombo(listOf(0x11 to false, 0x12 to false, 0x2E to true))
                    }
                }
            }
            .setNegativeButton("Close", null)
            .show()
    }

    private fun showQuickCommandDialog() {
        val input = EditText(this).apply { hint = "e.g. ipconfig | findstr IPv4" }
        AlertDialog.Builder(this)
            .setTitle("Quick PowerShell Command")
            .setView(input)
            .setPositiveButton("Run") { _, _ ->
                val cmd = input.text.toString().trim()
                if (cmd.isNotEmpty() && nativeHandle != 0L && connected) {
                    showToolResultDialog("Command Output", "Running: $cmd...")
                    DeskControlNative.nativeExecCommand(nativeHandle, nextToolReqId++, cmd)
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun showToolResultDialog(title: String, initialText: String) {
        val tv = TextView(this).apply {
            text = initialText
            textSize = 13f
            typeface = Typeface.MONOSPACE
            setPadding(32, 24, 32, 24)
        }
        toolResultTv = tv
        val scroll = ScrollView(this).apply { addView(tv) }
        AlertDialog.Builder(this)
            .setTitle(title)
            .setView(scroll)
            .setPositiveButton("Copy") { _, _ ->
                val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                cm.setPrimaryClip(ClipData.newPlainText("DeskControl", tv.text))
                toolResultTv = null
            }
            .setNegativeButton("Close") { _, _ -> toolResultTv = null }
            .setOnDismissListener { toolResultTv = null }
            .show()
    }

    override fun onPictureInPictureModeChanged(isInPictureInPictureMode: Boolean, newConfig: Configuration) {
        super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
        topBar.visibility = if (isInPictureInPictureMode) View.GONE else View.VISIBLE
        if (isInPictureInPictureMode) {
            macroScroll.visibility = View.GONE
        }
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
        val scroll = ScrollView(this).apply { addView(tv) }
        val input = EditText(this).apply { hint = "Type a message..." }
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
                        val mons = obj.optJSONArray("monitors")
                        monitorCount = (mons?.length() ?: 1).coerceAtLeast(1)
                        sessionTitleTv.text = "$host · $sas"
                        overlayTv.text = "Waiting for video frame..."
                        if (nativeHandle != 0L) {
                            DeskControlNative.nativeRequestKeyframe(nativeHandle)
                            syncConnectedDeviceToAccount(host, obj.optString("fingerprint", ""))
                            pendingSharedText?.let { txt ->
                                DeskControlNative.nativeUnicodeText(nativeHandle, txt)
                                pendingSharedText = null
                                Toast.makeText(this, "Sent shared text!", Toast.LENGTH_SHORT).show()
                            }
                        }
                    }
                    "ExecCommandOutput" -> {
                        val err = obj.optString("error", "")
                        val out = listOf(obj.optString("stdout", ""), obj.optString("stderr", ""))
                            .filter { it.isNotBlank() }
                            .joinToString("\n")
                        val msg = if (err.isNotBlank() && err != "null") {
                            "Error: $err"
                        } else {
                            "exit ${obj.optInt("exit_code", 0)}\n${out.ifBlank { "(no output)" }}"
                        }
                        toolResultTv?.text = msg
                    }
                    "OcrResult" -> {
                        val err = obj.optString("error", "")
                        val txt = obj.optString("text", "")
                        toolResultTv?.text = if (err.isNotBlank() && err != "null") {
                            "OCR Error: $err"
                        } else {
                            txt.ifBlank { "(No text detected)" }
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

    override fun onAudio(sampleRate: Int, channels: Int, timestampMs: Long, pcmData: ByteArray) {
        if (!audioEnabled || pcmData.isEmpty()) return
        try {
            if (audioTrack == null || audioTrackRate != sampleRate || audioTrackChannels != channels) {
                releaseAudioTrack()
                val chMask = if (channels == 1) AudioFormat.CHANNEL_OUT_MONO else AudioFormat.CHANNEL_OUT_STEREO
                val minBuf = AudioTrack.getMinBufferSize(sampleRate, chMask, AudioFormat.ENCODING_PCM_16BIT)
                val track = AudioTrack.Builder()
                    .setAudioAttributes(
                        AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                            .build()
                    )
                    .setAudioFormat(
                        AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(sampleRate)
                            .setChannelMask(chMask)
                            .build()
                    )
                    .setBufferSizeInBytes((minBuf * 2).coerceAtLeast(pcmData.size))
                    .setTransferMode(AudioTrack.MODE_STREAM)
                    .build()
                track.play()
                audioTrack = track
                audioTrackRate = sampleRate
                audioTrackChannels = channels
            }
            audioTrack?.write(pcmData, 0, pcmData.size)
        } catch (_: Throwable) {}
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
        releaseAudioTrack()
        if (nativeHandle != 0L) {
            DeskControlNative.nativeDisconnect(nativeHandle)
            DeskControlNative.nativeDestroy(nativeHandle)
            nativeHandle = 0L
        }
    }

    // ---------------- Cloud Account, Address Book & Auto-Update ----------------

    private fun relayHttpBase(): String {
        val raw = relayUrlEt.text.toString().trim().ifEmpty { DEFAULT_RELAY }.trimEnd('/')
        val noWs = raw.removeSuffix("/ws")
        return when {
            noWs.startsWith("wss://") -> "https://" + noWs.removePrefix("wss://")
            noWs.startsWith("ws://") -> "http://" + noWs.removePrefix("ws://")
            else -> noWs
        }
    }

    private fun httpJson(method: String, urlStr: String, bearer: String?, bodyJson: String?): Pair<Int, JSONObject> {
        val conn = (URL(urlStr).openConnection() as HttpURLConnection).apply {
            requestMethod = method
            connectTimeout = 7000
            readTimeout = 7000
            if (!bearer.isNullOrBlank()) setRequestProperty("Authorization", "Bearer $bearer")
            if (bodyJson != null) {
                doOutput = true
                setRequestProperty("Content-Type", "application/json")
            }
        }
        if (bodyJson != null) {
            conn.outputStream.use { it.write(bodyJson.toByteArray(Charsets.UTF_8)) }
        }
        val code = conn.responseCode
        val stream = if (code in 200..299) conn.inputStream else conn.errorStream
        val text = stream?.bufferedReader()?.readText() ?: "{}"
        return code to (try { JSONObject(text) } catch (_: Throwable) { JSONObject() })
    }

    private fun showAccountDialog() {
        val prefs = getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        val token = prefs.getString(KEY_ACC_TOKEN, null)
        val uname = prefs.getString(KEY_ACC_USER, null)
        if (!token.isNullOrBlank() && !uname.isNullOrBlank()) {
            fetchAndShowCloudDevices(token, uname)
            return
        }
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(40, 24, 40, 12)
        }
        val userEt = EditText(this).apply { hint = "Username" }
        val passEt = EditText(this).apply {
            hint = "Password"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
        }
        box.addView(userEt)
        box.addView(passEt)
        AlertDialog.Builder(this)
            .setTitle("Account Login / Register")
            .setView(box)
            .setPositiveButton("Login") { _, _ -> doAccountAuth("/api/login", userEt.text.toString(), passEt.text.toString()) }
            .setNeutralButton("Register") { _, _ -> doAccountAuth("/api/register", userEt.text.toString(), passEt.text.toString()) }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun doAccountAuth(endpoint: String, username: String, password: String) {
        Thread {
            try {
                val payload = JSONObject().put("username", username.trim()).put("password", password).toString()
                val (code, obj) = httpJson("POST", relayHttpBase() + endpoint, null, payload)
                mainHandler.post {
                    if (code == 200) {
                        val tok = obj.optString("token", "")
                        val un = obj.optString("username", username.trim())
                        getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
                            .putString(KEY_ACC_TOKEN, tok)
                            .putString(KEY_ACC_USER, un)
                            .apply()
                        accountBtn.text = "@$un"
                        Toast.makeText(this, "Signed in as $un", Toast.LENGTH_SHORT).show()
                        fetchAndShowCloudDevices(tok, un)
                    } else {
                        Toast.makeText(this, obj.optString("error", "Auth failed"), Toast.LENGTH_LONG).show()
                    }
                }
            } catch (e: Throwable) {
                mainHandler.post { Toast.makeText(this, "Auth error: ${e.message}", Toast.LENGTH_LONG).show() }
            }
        }.start()
    }

    private fun fetchAndShowCloudDevices(token: String, username: String) {
        Thread {
            try {
                val (code, obj) = httpJson("GET", relayHttpBase() + "/api/devices", token, null)
                mainHandler.post {
                    if (code != 200) {
                        getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().remove(KEY_ACC_TOKEN).remove(KEY_ACC_USER).apply()
                        accountBtn.text = "Account"
                        Toast.makeText(this, "Session expired, please login again.", Toast.LENGTH_SHORT).show()
                        return@post
                    }
                    val arr = obj.optJSONArray("devices")
                    val labels = mutableListOf<String>()
                    val ids = mutableListOf<String>()
                    val macs = mutableListOf<String>()
                    if (arr != null) {
                        for (i in 0 until arr.length()) {
                            val d = arr.getJSONObject(i)
                            val pid = d.optString("peer_id", "")
                            val alias = d.optString("alias", "").ifBlank { pid }
                            labels.add("$alias ($pid)")
                            ids.add(pid)
                            macs.add(d.optString("mac_address", ""))
                        }
                    }
                    if (labels.isEmpty()) {
                        AlertDialog.Builder(this)
                            .setTitle("@$username · Address Book")
                            .setMessage("No saved devices yet. Connect to a PC once to save it automatically.")
                            .setNeutralButton("Logout") { _, _ ->
                                getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().remove(KEY_ACC_TOKEN).remove(KEY_ACC_USER).apply()
                                accountBtn.text = "Account"
                            }
                            .setPositiveButton("OK", null)
                            .show()
                    } else {
                        AlertDialog.Builder(this)
                            .setTitle("@$username · Saved Devices")
                            .setItems(labels.toTypedArray()) { _, idx ->
                                targetIdEt.setText(ids[idx])
                                if (macs[idx].isNotBlank()) wolMacEt.setText(macs[idx])
                            }
                            .setNeutralButton("Logout") { _, _ ->
                                getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().remove(KEY_ACC_TOKEN).remove(KEY_ACC_USER).apply()
                                accountBtn.text = "Account"
                            }
                            .setNegativeButton("Close", null)
                            .show()
                    }
                }
            } catch (e: Throwable) {
                mainHandler.post { Toast.makeText(this, "Sync failed: ${e.message}", Toast.LENGTH_SHORT).show() }
            }
        }.start()
    }

    private fun syncConnectedDeviceToAccount(hostName: String, fingerprint: String) {
        val token = getSharedPreferences(PREFS, Context.MODE_PRIVATE).getString(KEY_ACC_TOKEN, null) ?: return
        val rawId = targetIdEt.text.toString().replace(Regex("\\D"), "")
        if (rawId.length != 9) return
        Thread {
            try {
                val payload = JSONObject()
                    .put("peer_id", rawId)
                    .put("alias", hostName)
                    .put("mac_address", wolMacEt.text.toString().trim())
                    .put("fingerprint", fingerprint)
                    .toString()
                httpJson("POST", relayHttpBase() + "/api/devices", token, payload)
            } catch (_: Throwable) {}
        }.start()
    }

    private fun checkAppUpdate() {
        Thread {
            try {
                val (code, obj) = httpJson("GET", relayHttpBase() + "/update.json", null, null)
                if (code == 200) {
                    val latest = obj.optString("android_version", obj.optString("version", APP_VERSION))
                    val apkUrl = obj.optString("android_url", relayHttpBase() + "/downloads/DeskControl-release.apk")
                    if (latest != APP_VERSION && latest.isNotBlank()) {
                        mainHandler.post {
                            AlertDialog.Builder(this)
                                .setTitle("Update Available (v$latest)")
                                .setMessage("A newer Android version is available.")
                                .setPositiveButton("Download APK") { _, _ ->
                                    startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(apkUrl)))
                                }
                                .setNegativeButton("Later", null)
                                .show()
                        }
                    }
                }
            } catch (_: Throwable) {}
        }.start()
    }
}
