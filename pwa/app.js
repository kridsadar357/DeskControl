import {
  generateIdentity,
  identityFromParts,
  signRegistration,
  sha256,
  NoiseXXInitiator,
} from './crypto.js';
import { encodeVersioned, decodeVersioned } from './protocol.js';

const STORAGE_RECENT = 'deskcontrol_pwa_recent_v1';
const STORAGE_IDENTITY = 'deskcontrol_pwa_identity_v1';
const STORAGE_CREDS = 'deskcontrol_pwa_creds_v1';
const STORAGE_UNATTENDED_NOTE = 'DeskControl Mobile';

let pendingAutoResume = null;
let userDisconnected = false;
let wakeLockSentinel = null;
let reconnectTimer = null;

async function requestWakeLock() {
  try {
    if ('wakeLock' in navigator && document.visibilityState === 'visible' && !wakeLockSentinel) {
      wakeLockSentinel = await navigator.wakeLock.request('screen');
      wakeLockSentinel.addEventListener('release', () => { wakeLockSentinel = null; });
    }
  } catch (_) {}
}

function releaseWakeLock() {
  try {
    if (wakeLockSentinel) {
      wakeLockSentinel.release();
      wakeLockSentinel = null;
    }
  } catch (_) {}
}

// Register Service Worker with immediate update + auto-reload on new version.
// Not when embedded (Thak calls): an auto-reload would drop the session, and for a
// shared session's owner that ends it for everyone.
if ('serviceWorker' in navigator && window.parent === window) {
  let refreshing = false;
  navigator.serviceWorker.addEventListener('controllerchange', () => {
    if (refreshing) return;
    refreshing = true;
    window.location.reload();
  });
  navigator.serviceWorker
    .register('/sw.js', { updateViaCache: 'none' })
    .then((reg) => {
      reg.update().catch(() => {});
      document.addEventListener('visibilitychange', () => {
        if (document.visibilityState === 'visible') reg.update().catch(() => {});
      });
    })
    .catch(() => {});
}

// DOM refs
const homeView = document.getElementById('home-view');
const viewerView = document.getElementById('viewer-view');
const relayPill = document.getElementById('relay-pill');
const relayStatusText = document.getElementById('relay-status-text');
const myPeerIdEl = document.getElementById('my-peer-id');
const connectForm = document.getElementById('connect-form');
const remoteIdInput = document.getElementById('remote-id');
const remotePwInput = document.getElementById('remote-pw');
const unattendedChk = document.getElementById('unattended-chk');
const totpChallengeForm = document.getElementById('totp-challenge-form');
const totpChallengeInput = document.getElementById('totp-challenge-input');
const connectErrorEl = document.getElementById('connect-error');
const recentListEl = document.getElementById('recent-list');
const refreshPresenceBtn = document.getElementById('refresh-presence-btn');

const sessionTitleEl = document.getElementById('session-title');
const sessionStatsEl = document.getElementById('session-stats');
const sessionSasEl = document.getElementById('session-sas');
const monitorSelect = document.getElementById('monitor-select');
const monitorRow = document.getElementById('monitor-row');
const qualitySelect = document.getElementById('quality-select');
const zoomResetBtn = document.getElementById('zoom-reset-btn');
const modeBtn = document.getElementById('mode-btn');
const kbdBtn = document.getElementById('kbd-btn');
const keysToggleBtn = document.getElementById('keys-toggle-btn');
const mobileKeysBar = document.getElementById('mobile-keys-bar');
const viewerToolbar = document.getElementById('viewer-toolbar');
const hideBarBtn = document.getElementById('hide-bar-btn');
const showBarBtn = document.getElementById('show-bar-btn');
const moreBtn = document.getElementById('more-btn');
const morePopover = document.getElementById('more-popover');
const togglePwBtn = document.getElementById('toggle-pw-btn');
const filesBtn = document.getElementById('files-btn');
const chatBtn = document.getElementById('chat-btn');
const disconnectBtn = document.getElementById('disconnect-btn');
const filesDrawer = document.getElementById('files-drawer');
const closeFilesBtn = document.getElementById('close-files-btn');
const filesDrivesBtn = document.getElementById('files-drives-btn');
const filesUpBtn = document.getElementById('files-up-btn');
const filesRefreshBtn = document.getElementById('files-refresh-btn');
const filesPathEl = document.getElementById('files-path');
const filesListEl = document.getElementById('files-list');
const filesStatusEl = document.getElementById('files-status');
const fileUploadInput = document.getElementById('file-upload-input');
const canvas = document.getElementById('remote-canvas');
const ctx2d = canvas.getContext('2d');
const overlayEl = document.getElementById('connecting-overlay');
const overlayTitleEl = document.getElementById('overlay-title');
const overlayStageEl = document.getElementById('overlay-stage');
const overlaySasEl = document.getElementById('overlay-sas');
const cancelConnectBtn = document.getElementById('cancel-connect-btn');
const kbdInput = document.getElementById('kbd-input');
const chatDrawer = document.getElementById('chat-drawer');
const closeChatBtn = document.getElementById('close-chat-btn');
const chatMessagesEl = document.getElementById('chat-messages');
const chatForm = document.getElementById('chat-form');
const chatInput = document.getElementById('chat-input');
const kbdHidePill = document.getElementById('kbd-hide-pill');
const shareBtn = document.getElementById('share-btn');
const shareDrawer = document.getElementById('share-drawer');
const shareBody = document.getElementById('share-body');
const shareTitle = document.getElementById('share-title');
const closeShareBtn = document.getElementById('close-share-btn');
const sharePill = document.getElementById('share-pill');

// ── Shared session helpers ──
const looksLikeShareCode = (pw) => {
  const c = (pw || '').replace(/[^A-Za-z0-9]/g, '');
  return c.length === 14 && c.slice(0, 2).toUpperCase() === 'DC';
};
// Optional deep link: /?id=123456789&share=DC-XXXX-XXXX-XXXX&name=Somchai (used by Thak Meeting).
const urlParams = new URLSearchParams(location.search);
const urlJoin = (() => {
  const id = (urlParams.get('id') || '').replace(/\D/g, '');
  const share = urlParams.get('share') || '';
  return id.length === 9 ? { id: Number(id), share } : null;
})();
const clientDisplayName = (urlParams.get('name') || '').trim().slice(0, 40) || STORAGE_UNATTENDED_NOTE;
// Embedding host (Thak) that may receive share events / send join commands.
// thak.app = web + Electron desktop; capacitor://localhost = iOS app; https://localhost = Android app
// (Capacitor defaults, see sign/web/capacitor.config.ts).
const EMBED_ORIGINS = ['https://thak.app', 'capacitor://localhost', 'https://localhost'];
const embedded = window.parent !== window;
function notifyEmbedder(type, data) {
  if (!embedded) return;
  for (const origin of EMBED_ORIGINS) {
    try { window.parent.postMessage({ source: 'deskcontrol', type, ...data }, origin); } catch {}
  }
}
let kbdOpen = false;
let kbdLastBlurAt = 0;

function loadOrCreateIdentity() {
  try {
    const raw = JSON.parse(localStorage.getItem(STORAGE_IDENTITY) || 'null');
    if (raw && Array.isArray(raw.edSeed) && Array.isArray(raw.xPriv) && typeof raw.idSalt === 'number') {
      return identityFromParts(new Uint8Array(raw.edSeed), new Uint8Array(raw.xPriv), raw.idSalt);
    }
  } catch {}
  const id = generateIdentity();
  try {
    localStorage.setItem(STORAGE_IDENTITY, JSON.stringify({
      edSeed: Array.from(id.edSeed),
      xPriv: Array.from(id.xPriv),
      idSalt: id.idSalt,
    }));
  } catch {}
  return id;
}

function loadSavedCreds() {
  try { return JSON.parse(localStorage.getItem(STORAGE_CREDS) || '{}'); } catch { return {}; }
}

function savePeerCreds(peerId, password, unattended) {
  const all = loadSavedCreds();
  all.lastPeerId = peerId;
  if (unattended && password) {
    all[String(peerId)] = { password, unattended: true };
  } else {
    all[String(peerId)] = { password: '', unattended: !!unattended };
  }
  localStorage.setItem(STORAGE_CREDS, JSON.stringify(all));
}

const identity = loadOrCreateIdentity();
myPeerIdEl.textContent = formatPeerId(identity.peerId);

// Restore last target ID & saved Unattended credentials on reopen
(() => {
  const all = loadSavedCreds();
  if (all.lastPeerId) {
    remoteIdInput.value = formatPeerId(all.lastPeerId);
    const saved = all[String(all.lastPeerId)];
    if (saved) {
      unattendedChk.checked = !!saved.unattended;
      if (saved.unattended && saved.password) remotePwInput.value = saved.password;
    }
  }
})();

if (urlJoin) {
  remoteIdInput.value = formatPeerId(urlJoin.id);
  if (urlJoin.share) {
    remotePwInput.value = urlJoin.share;
    unattendedChk.checked = false;
  }
}

let ws = null;
let relayOnline = false;
let onlinePeers = new Set();
let nextRequestId = 1;
let pingTimer = null;
let presenceTimer = null;

// Active viewer session state
let session = null;

function formatPeerId(n) {
  const s = String(n).padStart(9, '0');
  return `${s.slice(0, 3)} ${s.slice(3, 6)} ${s.slice(6, 9)}`;
}

function parsePeerId(raw) {
  const digits = raw.replace(/\D/g, '');
  if (digits.length !== 9) return null;
  const n = Number(digits);
  return n >= 100_000_000 && n <= 999_999_999 ? n : null;
}

function loadRecent() {
  try {
    return JSON.parse(localStorage.getItem(STORAGE_RECENT) || '[]');
  } catch {
    return [];
  }
}

function saveRecent(peerId, hostName, fp) {
  const list = loadRecent().filter((p) => p.peerId !== peerId);
  list.unshift({ peerId, alias: hostName || formatPeerId(peerId), fp: fp || '' });
  localStorage.setItem(STORAGE_RECENT, JSON.stringify(list.slice(0, 20)));
  renderRecent();
}

function renderRecent() {
  const list = loadRecent();
  if (list.length === 0) {
    recentListEl.innerHTML = '<p class="empty-note">No saved or recent devices yet.</p>';
    return;
  }
  recentListEl.innerHTML = '';
  for (const p of list) {
    const row = document.createElement('div');
    row.className = 'device-item';
    const isOn = onlinePeers.has(p.peerId);
    row.innerHTML = `
      <div class="dev-meta">
        <div class="dev-title">
          <span class="peer-dot ${isOn ? 'online' : ''}"></span>
          <span>${escapeHtml(p.alias)}</span>
        </div>
        <div class="dev-sub">${formatPeerId(p.peerId)}${p.fp ? ' · ' + escapeHtml(p.fp) : ''}</div>
      </div>
      <button type="button" class="btn-primary-sm">Connect</button>
    `;
    row.querySelector('button').onclick = () => {
      remoteIdInput.value = formatPeerId(p.peerId);
      const saved = loadSavedCreds()[String(p.peerId)];
      if (saved && saved.unattended && saved.password) {
        unattendedChk.checked = true;
        remotePwInput.value = saved.password;
      }
      startConnect(p.peerId);
    };
    recentListEl.appendChild(row);
  }
}

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

function setRelayState(kind, text) {
  relayPill.className = `status-pill ${kind}`;
  relayStatusText.textContent = text;
}

function relayWsUrl() {
  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
  return `${proto}//${location.host}/ws`;
}

function sendRelay(msg) {
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(encodeVersioned('RelayMessage', msg));
  }
}

function checkRecentPresence() {
  if (!relayOnline) return;
  const ids = loadRecent().map((p) => p.peerId);
  if (ids.length > 0) sendRelay({ type: 'CheckPeers', peerIds: ids });
}

function connectRelay() {
  if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) return;
  if (reconnectTimer) { clearTimeout(reconnectTimer); reconnectTimer = null; }
  setRelayState('connecting', 'Connecting...');
  relayOnline = false;
  ws = new WebSocket(relayWsUrl());
  ws.binaryType = 'arraybuffer';

  ws.onmessage = (ev) => {
    try {
      const msg = decodeVersioned('RelayMessage', new Uint8Array(ev.data));
      handleRelayMessage(msg);
    } catch (e) {
      console.warn('relay decode err', e);
    }
  };

  ws.onclose = () => {
    relayOnline = false;
    setRelayState('offline', 'Offline');
    if (pingTimer) clearInterval(pingTimer);
    if (presenceTimer) clearInterval(presenceTimer);
    if (session && !userDisconnected) {
      pendingAutoResume = session.targetId;
      if (session.sessionPingTimer) clearInterval(session.sessionPingTimer);
      try { if (session.decoder) session.decoder.close(); } catch {}
      session.decoder = null;
      session.decoderConfigured = false;
      session.connected = false;
      overlayEl.classList.remove('hidden');
      overlayTitleEl.textContent = 'Reconnecting...';
      overlayStageEl.textContent = 'Connection paused in background · Resuming...';
    }
    const delay = document.visibilityState === 'visible' ? 1000 : 3000;
    reconnectTimer = setTimeout(connectRelay, delay);
  };

  ws.onerror = () => {
    setRelayState('offline', 'Relay Error');
  };
}

function handleRelayMessage(msg) {
  if (msg.type === 'ServerChallenge') {
    sendRelay({
      type: 'RegisterPeer',
      peerId: identity.peerId,
      idSalt: identity.idSalt,
      ed25519Pk: identity.edPub,
      x25519Pk: identity.xPub,
      signature: signRegistration(identity, msg.nonce),
      localCandidates: { tcpAddrs: [], udpAddrs: [] },
    });
  } else if (msg.type === 'Registered') {
    relayOnline = true;
    setRelayState('online', 'Ready');
    checkRecentPresence();
    pingTimer = setInterval(() => sendRelay({ type: 'Ping', tsMs: Date.now() }), 20000);
    presenceTimer = setInterval(checkRecentPresence, 10000);
    if (pendingAutoResume != null && !userDisconnected) {
      const tid = pendingAutoResume;
      pendingAutoResume = null;
      startConnect(tid, true);
    }
    if (urlJoin && !urlJoin.used && !session) {
      urlJoin.used = true;
      if (urlJoin.share) startConnect(urlJoin.id);
    }
  } else if (msg.type === 'PeersStatus') {
    onlinePeers = new Set(msg.online);
    renderRecent();
  } else if (msg.type === 'ConnectAck') {
    if (session && session.requestId === msg.requestId) {
      session.sessionId = msg.sessionId;
      session.noise = new NoiseXXInitiator(identity);
      session.stage = 'handshake';
      overlayStageEl.textContent = 'Running Noise_XX E2E handshake...';
      const m1 = session.noise.writeMsg1();
      sendRelay({ type: 'RelayData', sessionId: msg.sessionId, data: m1 });
    }
  } else if (msg.type === 'ConnectError') {
    if (session && session.requestId === msg.requestId) {
      teardownSession(msg.reason || 'Connection failed');
    }
  } else if (msg.type === 'RelayData') {
    if (session && session.sessionId === msg.sessionId) {
      handleSessionBytes(msg.data);
    }
  } else if (msg.type === 'CloseSession') {
    if (session && session.sessionId === msg.sessionId) {
      teardownSession(msg.reason || 'Session closed by host');
    }
  }
}

function startConnect(targetId, isResume = false) {
  userDisconnected = false;
  if (!isResume) pendingAutoResume = null;
  if (!relayOnline) {
    if (isResume) {
      pendingAutoResume = targetId;
      return;
    }
    showConnectError('Relay is offline. Please wait...');
    return;
  }
  connectErrorEl.classList.add('hidden');
  const reqId = nextRequestId++;
  session = {
    requestId: reqId,
    targetId,
    sessionId: null,
    stage: 'dialing',
    noise: null,
    channel: null,
    peer: null,
    connected: false,
    permissions: { allowInput: true, allowClipboard: true, allowFileTransfer: true, allowAudio: true },
    audioEnabled: false,
    blankScreen: false,
    blockInput: false,
    nextToolReqId: 1,
    monitors: [],
    activeMonitor: 0,
    cursorX: 0.5,
    cursorY: 0.5,
    touchpadMode: true,
    viewScale: 1,
    viewPanX: 0,
    viewPanY: 0,
    decoder: null,
    sps: null,
    pps: null,
    decoderConfigured: false,
    frameCount: 0,
    fpsWindowStart: performance.now(),
    nextChatId: 1,
    unreadChat: 0,
    remoteDir: '',
    remoteEntries: [],
    nextListReqId: 1,
    nextTransferId: 100,
    downloads: new Map(),
    sessionPingTimer: null,
  };

  homeView.classList.add('hidden');
  viewerView.classList.remove('hidden');
  overlayEl.classList.remove('hidden');
  overlayTitleEl.textContent = `Connecting to ${formatPeerId(targetId)}`;
  overlayStageEl.textContent = 'Contacting peer via relay...';
  overlaySasEl.classList.add('hidden');
  sessionTitleEl.textContent = formatPeerId(targetId);
  sessionSasEl.textContent = '---';
  monitorRow.classList.add('hidden');
  chatMessagesEl.innerHTML = '';

  sendRelay({
    type: 'ConnectRequest',
    requestId: reqId,
    targetId,
    directCandidates: { tcpAddrs: [], udpAddrs: [] },
  });
}

function teardownSession(errorMsg) {
  if (session) {
    if (session.sessionPingTimer) clearInterval(session.sessionPingTimer);
    if (session.sessionId != null) {
      if (session.channel) {
        try { sendSession({ type: 'Disconnect', reason: 'viewer disconnected' }); } catch {}
      }
      sendRelay({ type: 'CloseSession', sessionId: session.sessionId, reason: 'closed' });
    }
    if (session.decoder) {
      try { session.decoder.close(); } catch {}
    }
  }
  session = null;
  canvas.style.transform = '';
  zoomResetBtn.classList.add('hidden');
  morePopover.classList.add('hidden');
  mobileKeysBar.classList.add('hidden');
  viewerToolbar.classList.remove('hidden');
  showBarBtn.classList.add('hidden');
  viewerView.classList.add('hidden');
  homeView.classList.remove('hidden');
  chatDrawer.classList.add('hidden');
  chatDrawer.classList.remove('kbd-open');
  filesDrawer.classList.add('hidden');
  shareDrawer.classList.add('hidden');
  sharePill.classList.add('hidden');
  shareBtn.textContent = '👥';
  notifyEmbedder('disconnected', { reason: errorMsg || '' });
  if (totpChallengeForm) totpChallengeForm.classList.add('hidden');
  gestureHint.classList.add('hidden');
  hideKeyboard();
  releaseWakeLock();
  pendingAutoResume = null;
  if (errorMsg) showConnectError(errorMsg);
}

function showConnectError(msg) {
  connectErrorEl.textContent = msg;
  connectErrorEl.classList.remove('hidden');
}

function sendSession(msg) {
  if (!session || !session.channel || session.sessionId == null) return;
  const plain = encodeVersioned('SessionMessage', msg);
  const packets = session.channel.encryptFrame(plain);
  for (const pkt of packets) {
    sendRelay({ type: 'RelayData', sessionId: session.sessionId, data: pkt });
  }
}

function handleSessionBytes(packet) {
  if (!session) return;
  if (session.stage === 'handshake') {
    try {
      const { msg3, channel, peer } = session.noise.processMsg2AndWriteMsg3(
        packet,
        decodeVersioned,
        encodeVersioned,
        session.targetId
      );
      session.channel = channel;
      session.peer = peer;
      session.stage = 'auth';
      sendRelay({ type: 'RelayData', sessionId: session.sessionId, data: msg3 });

      overlaySasEl.textContent = `E2E SAS: ${peer.sessionSas} · FP: ${peer.fingerprint}`;
      overlaySasEl.classList.remove('hidden');
      sessionSasEl.textContent = peer.sessionSas;
      overlayStageEl.textContent = 'Authenticating...';

      const pw = remotePwInput.value.trim();
      sendSession({
        type: 'AuthRequest',
        mode: looksLikeShareCode(pw) ? 'ShareJoin' : unattendedChk.checked ? 'Unattended' : 'Attended',
        password: pw.length ? pw : null,
        clientName: clientDisplayName,
        requestedPermissions: { allowInput: true, allowClipboard: true, allowFileTransfer: true, allowAudio: true },
        totpCode: null,
      });
    } catch (e) {
      teardownSession(`Handshake failed: ${e.message}`);
    }
    return;
  }

  try {
    const plain = session.channel.decryptPacket(packet);
    if (!plain) return;
    const msg = decodeVersioned('SessionMessage', plain);
    handleSessionMessage(msg);
  } catch (e) {
    console.warn('decrypt/decode error', e);
  }
}

function handleSessionMessage(msg) {
  if (!session) return;
  if (msg.type === 'AuthStatusUpdate') {
    const st = msg.status;
    if (st.type === 'WaitingHostConsent') {
      if (totpChallengeForm) totpChallengeForm.classList.add('hidden');
      overlayStageEl.textContent = looksLikeShareCode(remotePwInput.value)
        ? 'Waiting for the session owner to let you in...'
        : 'Waiting for host user to click Accept...';
    } else if (st.type === 'TotpRequired') {
      overlayStageEl.textContent = '2FA Verification Required';
      if (totpChallengeForm && totpChallengeInput) {
        totpChallengeForm.classList.remove('hidden');
        totpChallengeInput.value = '';
        setTimeout(() => totpChallengeInput.focus(), 60);
      }
    } else if (st.type === 'Accepted') {
      if (totpChallengeForm) totpChallengeForm.classList.add('hidden');
      session.connected = true;
      session.permissions = msg.permissions;
      session.monitors = msg.monitors || [];
      const primary = session.monitors.find((m) => m.isPrimary) || session.monitors[0];
      session.activeMonitor = primary ? primary.index : 0;
      sessionTitleEl.textContent = msg.hostName ? `${msg.hostName}` : formatPeerId(session.targetId);
      overlayStageEl.textContent = 'Waiting for first video frame...';
      session.isShareJoin = looksLikeShareCode(remotePwInput.value);
      if (!session.isShareJoin) {
        // Share codes are one-meeting invitations: never store them as credentials.
        saveRecent(session.targetId, msg.hostName, session.peer?.fingerprint);
        savePeerCreds(session.targetId, remotePwInput.value.trim(), unattendedChk.checked);
        saveDeviceToCloud(session.targetId, msg.hostName || '', session.peer?.fingerprint || '');
      } else {
        session.permissions.allowInput = false; // until the owner hands over control
      }
      notifyEmbedder('connected', { peerId: session.targetId, shared: session.isShareJoin });
      maybeShowGestureHint();
      requestWakeLock();
      populateMonitors();
      initVideoDecoder();
      sendSession({ type: 'RequestKeyframe' });
      session.sessionPingTimer = setInterval(() => {
        sendSession({ type: 'Ping', tsMs: Date.now() });
      }, 2000);
    } else if (st.type === 'Denied') {
      teardownSession(`Connection denied: ${st.reason}`);
    } else if (st.type === 'InvalidCredentials') {
      teardownSession('Invalid password / OTP');
    } else if (st.type === 'RateLimited') {
      teardownSession(`Too many attempts. Retry in ${st.retryAfterSecs}s`);
    }
  } else if (msg.type === 'VideoFrame') {
    handleVideoFrame(msg.packet);
  } else if (msg.type === 'Pong') {
    const rtt = Math.max(0, Date.now() - msg.tsMs);
    session.lastRtt = rtt;
  } else if (msg.type === 'Chat') {
    appendChatBubble(msg.chat, false);
    if (chatDrawer.classList.contains('hidden')) {
      session.unreadChat++;
      chatBtn.textContent = `💬${session.unreadChat}`;
    }
  } else if (msg.type === 'File') {
    handleFileMessage(msg.file);
  } else if (msg.type === 'Audio') {
    handleAudioPacket(msg.packet);
  } else if (msg.type === 'ExecCommandOutput') {
    if (msg.error) {
      toolsOutputEl.textContent = `Error: ${msg.error}`;
    } else {
      const out = [msg.stdout, msg.stderr].filter((s) => s && s.trim()).join('\n');
      toolsOutputEl.textContent = `$ exit ${msg.exitCode}\n${out || '(no output)'}`;
    }
  } else if (msg.type === 'OcrResult') {
    if (msg.error) {
      toolsOutputEl.textContent = `OCR Error: ${msg.error}`;
    } else {
      toolsOutputEl.textContent = msg.text ? msg.text : '(No text detected on screen)';
    }
  } else if (msg.type === 'ShareInfo') {
    session.shareCode = msg.shareCode;
    openShareDrawer();
    notifyEmbedder('share-info', {
      peerId: session.targetId,
      shareCode: msg.shareCode,
      inviteUrl: shareInviteUrl(session.targetId, msg.shareCode),
    });
  } else if (msg.type === 'ShareJoinRequest') {
    openShareDrawer();
    try { navigator.vibrate?.(80); } catch {}
  } else if (msg.type === 'ShareState') {
    applyShareState(msg);
  } else if (msg.type === 'Disconnect') {
    teardownSession(msg.reason || 'Disconnected by host');
  }
}

function shareInviteUrl(peerId, code) {
  return `${location.origin}/?id=${peerId}&share=${encodeURIComponent(code)}`;
}

function isShareMember() {
  return !!(session && session.share && session.share.you !== 0);
}

function applyShareState(st) {
  if (!session) return;
  if (!st.active) {
    session.share = null;
    session.shareCode = null;
  } else {
    session.share = st;
    if (st.you !== 0) {
      // Members may only send input while they hold control.
      const had = session.permissions.allowInput;
      session.permissions.allowInput = st.controller === st.you;
      if (had && !session.permissions.allowInput) hideKeyboard();
    }
  }
  updateSharePill();
  if (!shareDrawer.classList.contains('hidden')) renderShareDrawer();
  notifyEmbedder('share-state', { state: st });
}

function controllerName(st) {
  if (st.controller == null) return st.ownerName;
  if (st.controller === st.you) return 'You';
  return st.members.find((m) => m.memberId === st.controller)?.name || 'Someone';
}

function updateSharePill() {
  const st = session?.share;
  if (!st) {
    sharePill.classList.add('hidden');
    shareBtn.textContent = '👥';
    return;
  }
  if (st.you !== 0) {
    sharePill.textContent = `Shared by ${st.ownerName} · ${controllerName(st)} ${st.controller === st.you ? 'have' : 'has'} control`;
    sharePill.classList.remove('hidden');
    shareBtn.textContent = st.controller === st.you ? '🖐✓' : '🖐';
  } else {
    const waiting = st.members.filter((m) => !m.admitted || m.wantsControl).length;
    const inSession = st.members.filter((m) => m.admitted).length;
    sharePill.textContent = `Sharing · ${inSession} watching`;
    sharePill.classList.remove('hidden');
    shareBtn.textContent = waiting ? `👥${waiting}` : '👥';
  }
}

function openShareDrawer() {
  chatDrawer.classList.add('hidden');
  filesDrawer.classList.add('hidden');
  shareDrawer.classList.remove('hidden');
  renderShareDrawer();
}

const esc = (t) => String(t).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

function renderShareDrawer() {
  if (!session) return;
  const st = session.share;
  if (st && st.you !== 0) {
    // ── Member view ──
    shareTitle.textContent = `Shared by ${st.ownerName}`;
    const mine = st.controller === st.you;
    const waiting = st.members.some((m) => m.memberId === st.you && m.wantsControl);
    shareBody.innerHTML = `
      <div class="share-label">Who has control</div>
      <div class="share-row controls"><div class="who"><strong>${esc(controllerName(st))}</strong></div></div>
      <div class="share-actions">
        ${mine
          ? '<button class="btn-ghost-sm" data-act="release">Release control</button>'
          : waiting
            ? '<button class="btn-ghost-sm" disabled>Waiting for control…</button>'
            : '<button class="btn-primary-sm" data-act="request">Request control</button>'}
      </div>
      <div class="share-label">In the session</div>
      <div class="share-row"><div class="who">${esc(st.ownerName)} <small>owner</small></div></div>
      ${st.members.map((m) => `<div class="share-row"><div class="who">${esc(m.name)}${m.memberId === st.you ? ' <small>you</small>' : ''}</div></div>`).join('')}
      <div class="share-note">Only ${esc(st.ownerName)} can end this session. Disconnect (✕) only takes you out.</div>`;
    return;
  }
  // ── Owner view ──
  shareTitle.textContent = 'Share session';
  if (!st || !session.shareCode) {
    shareBody.innerHTML = `
      <div class="share-note">Let people in your meeting watch this computer, and hand them the keyboard and mouse when you choose.</div>
      <div class="share-note">• You admit each person<br>• Only you can end the session<br>• Guests can't use clipboard, files or commands</div>
      <div class="share-actions"><button class="btn-primary-sm" data-act="start">Start sharing</button></div>`;
    return;
  }
  const pending = st.members.filter((m) => !m.admitted);
  const inside = st.members.filter((m) => m.admitted);
  shareBody.innerHTML = `
    <div class="share-label">Share code</div>
    <div class="share-code">${esc(session.shareCode)}</div>
    <div class="share-actions">
      <button class="btn-ghost-sm" data-act="copy-code">Copy ID + code</button>
      <button class="btn-ghost-sm" data-act="copy-link">Copy invite link</button>
    </div>
    ${pending.length ? `<div class="share-label">Wants to join</div>` + pending.map((m) => `
      <div class="share-row pending">
        <div class="who">${esc(m.name)}<small>${esc(m.peerId)}</small></div>
        <button class="btn-primary-sm" data-act="admit" data-id="${m.memberId}">Admit</button>
        <button class="btn-ghost-sm" data-act="deny" data-id="${m.memberId}">Deny</button>
      </div>`).join('') : ''}
    <div class="share-label">In the session</div>
    <div class="share-row ${st.controller == null ? 'controls' : ''}">
      <div class="who"><strong>${esc(st.ownerName)}</strong><small>you · owner${st.controller == null ? ' · has control' : ''}</small></div>
      ${st.controller != null ? '<button class="btn-ghost-sm" data-act="take-back">Take back control</button>' : ''}
    </div>
    ${inside.map((m) => `
      <div class="share-row ${st.controller === m.memberId ? 'controls' : ''}">
        <div class="who"><strong>${esc(m.name)}</strong>${m.wantsControl ? ' <span class="share-tag">wants control</span>' : ''}
          <small>${m.role === 'Controller' ? 'can control' : 'viewer'}${st.controller === m.memberId ? ' · has control' : ''}</small></div>
        ${st.controller !== m.memberId ? `<button class="btn-primary-sm" data-act="give" data-id="${m.memberId}">Give control</button>` : ''}
        <button class="btn-ghost-sm" data-act="role" data-id="${m.memberId}" data-role="${m.role === 'Controller' ? 'Viewer' : 'Controller'}">${m.role === 'Controller' ? 'Make viewer' : 'Allow control'}</button>
        <button class="btn-danger-sm" data-act="kick" data-id="${m.memberId}">Remove</button>
      </div>`).join('')}
    ${inside.length === 0 ? '<div class="share-note">Nobody has joined yet. Share the code or the invite link in your meeting.</div>' : ''}
    <div class="share-actions"><button class="btn-danger-sm" data-act="stop">Stop sharing</button></div>`;
}

shareBtn.onclick = () => {
  if (!session || !session.connected) return;
  if (!shareDrawer.classList.contains('hidden')) {
    shareDrawer.classList.add('hidden');
  } else {
    openShareDrawer();
  }
};
closeShareBtn.onclick = () => shareDrawer.classList.add('hidden');
shareBody.addEventListener('click', async (e) => {
  const btn = e.target.closest('button[data-act]');
  if (!btn || !session) return;
  const id = btn.dataset.id != null ? Number(btn.dataset.id) : null;
  switch (btn.dataset.act) {
    case 'start': sendSession({ type: 'ShareStart' }); break;
    case 'stop': sendSession({ type: 'ShareStop' }); break;
    case 'admit': sendSession({ type: 'ShareAdmit', memberId: id, admit: true }); break;
    case 'deny': sendSession({ type: 'ShareAdmit', memberId: id, admit: false }); break;
    case 'give': sendSession({ type: 'ShareGiveControl', memberId: id }); break;
    case 'take-back': sendSession({ type: 'ShareGiveControl', memberId: null }); break;
    case 'role': sendSession({ type: 'ShareSetRole', memberId: id, role: btn.dataset.role }); break;
    case 'kick': sendSession({ type: 'ShareKick', memberId: id }); break;
    case 'request': sendSession({ type: 'ShareRequestControl' }); break;
    case 'release': sendSession({ type: 'ShareReleaseControl' }); break;
    case 'copy-code':
      try { await navigator.clipboard.writeText(`${formatPeerId(session.targetId)} ${session.shareCode}`); btn.textContent = 'Copied'; } catch {}
      break;
    case 'copy-link':
      try { await navigator.clipboard.writeText(shareInviteUrl(session.targetId, session.shareCode)); btn.textContent = 'Copied'; } catch {}
      break;
  }
});

// Thak Meeting (embedding page) can ask this viewer to join a shared session.
window.addEventListener('message', (e) => {
  if (!EMBED_ORIGINS.includes(e.origin)) return;
  const d = e.data || {};
  if (d.target !== 'deskcontrol') return;
  if (d.type === 'join' && /^\d{9}$/.test(String(d.id || '')) && looksLikeShareCode(d.share)) {
    remoteIdInput.value = formatPeerId(Number(d.id));
    remotePwInput.value = d.share;
    unattendedChk.checked = false;
    startConnect(Number(d.id));
  } else if (d.type === 'start-share' && session?.connected && !isShareMember()) {
    sendSession({ type: 'ShareStart' });
  } else if (d.type === 'disconnect' && session) {
    teardownSession();
  }
});

function populateMonitors() {
  if (!session || session.monitors.length <= 1) {
    monitorRow.classList.add('hidden');
    return;
  }
  monitorSelect.innerHTML = '';
  for (const m of session.monitors) {
    const opt = document.createElement('option');
    opt.value = String(m.index);
    opt.textContent = `Mon ${m.index + 1} (${m.width}x${m.height})`;
    if (m.index === session.activeMonitor) opt.selected = true;
    monitorSelect.appendChild(opt);
  }
  monitorRow.classList.remove('hidden');
}

// ---------------- WebCodecs H.264 Annex-B Decoder ----------------
function splitAnnexBNalus(data) {
  const nalus = [];
  let i = 0;
  const starts = [];
  while (i < data.length - 3) {
    if (data[i] === 0 && data[i + 1] === 0) {
      if (data[i + 2] === 1) {
        starts.push({ sc: i, payload: i + 3 });
        i += 3;
        continue;
      }
      if (i + 3 < data.length && data[i + 2] === 0 && data[i + 3] === 1) {
        starts.push({ sc: i, payload: i + 4 });
        i += 4;
        continue;
      }
    }
    i++;
  }
  for (let k = 0; k < starts.length; k++) {
    const end = k + 1 < starts.length ? starts[k + 1].sc : data.length;
    nalus.push(data.subarray(starts[k].payload, end));
  }
  return nalus;
}

function initVideoDecoder() {
  if (!('VideoDecoder' in window)) {
    overlayStageEl.textContent = 'This browser does not support WebCodecs VideoDecoder (use iOS 16.4+ Safari or Chrome).';
    return;
  }
  session.decoder = new VideoDecoder({
    output: (frame) => {
      if (!session) { frame.close(); return; }
      overlayEl.classList.add('hidden');
      if (canvas.width !== frame.displayWidth || canvas.height !== frame.displayHeight) {
        canvas.width = frame.displayWidth;
        canvas.height = frame.displayHeight;
      }
      ctx2d.drawImage(frame, 0, 0);
      if (session.touchpadMode) drawVirtualCursor();
      frame.close();

      session.frameCount++;
      const elapsed = performance.now() - session.fpsWindowStart;
      if (elapsed >= 1000) {
        const fps = Math.round((session.frameCount * 1000) / elapsed);
        const rtt = session.lastRtt != null ? `${session.lastRtt}ms` : '--';
        sessionStatsEl.textContent = `${rtt} · ${fps}fps`;
        session.frameCount = 0;
        session.fpsWindowStart = performance.now();
      }
    },
    error: (e) => {
      console.warn('VideoDecoder error:', e);
      if (session) {
        session.decoderConfigured = false;
        sendSession({ type: 'RequestKeyframe' });
      }
    },
  });
}

function drawVirtualCursor() {
  if (!session) return;
  const x = session.cursorX * canvas.width;
  const y = session.cursorY * canvas.height;
  ctx2d.save();
  ctx2d.beginPath();
  ctx2d.arc(x, y, 7, 0, Math.PI * 2);
  ctx2d.fillStyle = 'rgba(37, 99, 235, 0.85)';
  ctx2d.fill();
  ctx2d.lineWidth = 2;
  ctx2d.strokeStyle = '#ffffff';
  ctx2d.stroke();
  ctx2d.restore();
}

function handleVideoFrame(pkt) {
  if (!session || !session.decoder || pkt.codec !== 'H264AnnexB') return;
  const nalus = splitAnnexBNalus(pkt.data);
  let hasIdr = pkt.isKeyframe;
  for (const n of nalus) {
    if (n.length === 0) continue;
    const ntype = n[0] & 0x1f;
    if (ntype === 7) session.sps = new Uint8Array(n);
    else if (ntype === 8) session.pps = new Uint8Array(n);
    else if (ntype === 5) hasIdr = true;
  }

  if (!session.decoderConfigured) {
    if (!hasIdr) return;
    let codecStr = 'avc1.42E01E';
    if (session.sps && session.sps.length >= 4) {
      const p = session.sps[1].toString(16).padStart(2, '0');
      const c = session.sps[2].toString(16).padStart(2, '0');
      const l = session.sps[3].toString(16).padStart(2, '0');
      codecStr = `avc1.${p}${c}${l}`;
    }
    session.decoder.configure({ codec: codecStr, optimizeForLatency: true });
    session.decoderConfigured = true;
  }

  try {
    session.decoder.decode(new EncodedVideoChunk({
      type: hasIdr ? 'key' : 'delta',
      timestamp: pkt.timestampMs * 1000,
      data: pkt.data,
    }));
  } catch (e) {
    console.warn('decode skip', e);
  }
}

// ---------------- Mobile Touchpad, Direct Touch, Long-Press R-Click, Drag & Pinch ----------------
let activeTouches = new Map();
let touchMoved = false;
let touchStartTime = 0;
let lastTapTime = 0;
let dragHolding = false;
let dragLock = false;
let longPressTimer = null;
let lastTwoFingerCenter = null;
let lastPinchDist = null;
const dragLockBtn = document.getElementById('drag-lock-btn');

function clearLongPress() {
  if (longPressTimer) {
    clearTimeout(longPressTimer);
    longPressTimer = null;
  }
}

function applyCanvasTransform() {
  if (!session) return;
  if (session.viewScale <= 1.01) {
    session.viewScale = 1;
    session.viewPanX = 0;
    session.viewPanY = 0;
    canvas.style.transform = '';
    zoomResetBtn.classList.add('hidden');
  } else {
    canvas.style.transform = `translate(${session.viewPanX}px, ${session.viewPanY}px) scale(${session.viewScale})`;
    zoomResetBtn.textContent = `${session.viewScale.toFixed(1)}x`;
    zoomResetBtn.classList.remove('hidden');
  }
}

canvas.addEventListener('touchstart', (e) => {
  if (!session || !session.connected || !session.permissions.allowInput) return;
  e.preventDefault();
  // Dismiss any soft keyboard (remote typing or chat) when the user touches the remote screen
  if (kbdOpen || document.activeElement === kbdInput || document.activeElement === chatInput) {
    hideKeyboard();
  }
  touchMoved = false;
  touchStartTime = performance.now();
  clearLongPress();
  for (const t of e.changedTouches) {
    activeTouches.set(t.identifier, { x: t.clientX, y: t.clientY });
  }
  if (activeTouches.size === 1) {
    const now = performance.now();
    // Double-tap-and-hold OR Drag Lock -> hold Left Mouse Button while dragging
    if (dragLock || now - lastTapTime < 280) {
      dragHolding = true;
      if (!session.touchpadMode) {
        const t = e.changedTouches[0];
        const rect = canvas.getBoundingClientRect();
        session.cursorX = Math.min(1, Math.max(0, (t.clientX - rect.left) / Math.max(1, rect.width)));
        session.cursorY = Math.min(1, Math.max(0, (t.clientY - rect.top) / Math.max(1, rect.height)));
        sendSession({ type: 'Input', event: { type: 'MouseMove', xNorm: session.cursorX, yNorm: session.cursorY, monitorIndex: session.activeMonitor } });
      }
      haptic(20);
      sendSession({
        type: 'Input',
        event: { type: 'MouseButton', button: 'Left', pressed: true, xNorm: session.cursorX, yNorm: session.cursorY, monitorIndex: session.activeMonitor },
      });
    } else {
      // Long-press (480ms without moving) -> Right-Click
      longPressTimer = setTimeout(() => {
        if (!touchMoved && activeTouches.size === 1 && !dragHolding) {
          touchMoved = true;
          haptic(25);
          sendClick('Right');
        }
      }, 480);
    }
  } else {
    clearLongPress();
  }
  if (activeTouches.size === 2) {
    const pts = Array.from(activeTouches.values());
    lastTwoFingerCenter = { x: (pts[0].x + pts[1].x) / 2, y: (pts[0].y + pts[1].y) / 2 };
    lastPinchDist = Math.hypot(pts[0].x - pts[1].x, pts[0].y - pts[1].y);
  }
}, { passive: false });

canvas.addEventListener('touchmove', (e) => {
  if (!session || !session.connected || !session.permissions.allowInput) return;
  e.preventDefault();
  if (activeTouches.size === 1) {
    const t = e.changedTouches[0];
    const prev = activeTouches.get(t.identifier);
    if (!prev) return;
    const dx = t.clientX - prev.x;
    const dy = t.clientY - prev.y;
    if (Math.abs(dx) > 3 || Math.abs(dy) > 3) {
      touchMoved = true;
      clearLongPress();
    }
    activeTouches.set(t.identifier, { x: t.clientX, y: t.clientY });

    const rect = canvas.getBoundingClientRect();
    if (session.touchpadMode) {
      session.cursorX = Math.min(1, Math.max(0, session.cursorX + (dx / Math.max(1, rect.width)) * 1.35));
      session.cursorY = Math.min(1, Math.max(0, session.cursorY + (dy / Math.max(1, rect.height)) * 1.35));
    } else {
      session.cursorX = Math.min(1, Math.max(0, (t.clientX - rect.left) / Math.max(1, rect.width)));
      session.cursorY = Math.min(1, Math.max(0, (t.clientY - rect.top) / Math.max(1, rect.height)));
    }
    sendSession({
      type: 'Input',
      event: { type: 'MouseMove', xNorm: session.cursorX, yNorm: session.cursorY, monitorIndex: session.activeMonitor },
    });
  } else if (activeTouches.size === 2) {
    clearLongPress();
    for (const t of e.changedTouches) activeTouches.set(t.identifier, { x: t.clientX, y: t.clientY });
    const pts = Array.from(activeTouches.values());
    const center = { x: (pts[0].x + pts[1].x) / 2, y: (pts[0].y + pts[1].y) / 2 };
    const dist = Math.hypot(pts[0].x - pts[1].x, pts[0].y - pts[1].y);

    if (lastPinchDist != null && Math.abs(dist - lastPinchDist) > 4) {
      touchMoved = true;
      session.viewScale = Math.min(4.0, Math.max(1.0, session.viewScale * (dist / Math.max(1, lastPinchDist))));
      lastPinchDist = dist;
    }
    if (lastTwoFingerCenter != null) {
      const dx = center.x - lastTwoFingerCenter.x;
      const dy = center.y - lastTwoFingerCenter.y;
      if (Math.abs(dx) > 3 || Math.abs(dy) > 3) {
        touchMoved = true;
        if (session.viewScale > 1.05) {
          session.viewPanX += dx;
          session.viewPanY += dy;
        } else {
          sendSession({ type: 'Input', event: { type: 'MouseWheel', deltaX: 0, deltaY: Math.round(dy * 2) } });
        }
        lastTwoFingerCenter = center;
      }
    }
    applyCanvasTransform();
  }
}, { passive: false });

canvas.addEventListener('touchend', (e) => {
  if (!session || !session.connected || !session.permissions.allowInput) return;
  e.preventDefault();
  clearLongPress();
  const countBefore = activeTouches.size;
  const elapsed = performance.now() - touchStartTime;
  const t0 = e.changedTouches[0];
  if (dragHolding) {
    dragHolding = false;
    sendSession({
      type: 'Input',
      event: { type: 'MouseButton', button: 'Left', pressed: false, xNorm: session.cursorX, yNorm: session.cursorY, monitorIndex: session.activeMonitor },
    });
  } else if (!touchMoved && elapsed < 300) {
    if (countBefore === 1) {
      if (!session.touchpadMode && t0) {
        const rect = canvas.getBoundingClientRect();
        session.cursorX = Math.min(1, Math.max(0, (t0.clientX - rect.left) / Math.max(1, rect.width)));
        session.cursorY = Math.min(1, Math.max(0, (t0.clientY - rect.top) / Math.max(1, rect.height)));
      }
      sendClick('Left');
      lastTapTime = performance.now();
    } else if (countBefore === 2) {
      sendClick('Right');
    }
  }
  for (const t of e.changedTouches) activeTouches.delete(t.identifier);
  if (activeTouches.size < 2) {
    lastTwoFingerCenter = null;
    lastPinchDist = null;
  }
}, { passive: false });

// Also support desktop browser mouse testing
canvas.addEventListener('mousemove', (e) => {
  if (!session || !session.connected || !session.permissions.allowInput || session.touchpadMode) return;
  const rect = canvas.getBoundingClientRect();
  session.cursorX = Math.min(1, Math.max(0, (e.clientX - rect.left) / Math.max(1, rect.width)));
  session.cursorY = Math.min(1, Math.max(0, (e.clientY - rect.top) / Math.max(1, rect.height)));
  sendSession({ type: 'Input', event: { type: 'MouseMove', xNorm: session.cursorX, yNorm: session.cursorY, monitorIndex: session.activeMonitor } });
});
canvas.addEventListener('mousedown', (e) => {
  if (!session || !session.connected || !session.permissions.allowInput) return;
  const btn = e.button === 2 ? 'Right' : e.button === 1 ? 'Middle' : 'Left';
  sendSession({ type: 'Input', event: { type: 'MouseButton', button: btn, pressed: true, xNorm: session.cursorX, yNorm: session.cursorY, monitorIndex: session.activeMonitor } });
});
canvas.addEventListener('mouseup', (e) => {
  if (!session || !session.connected || !session.permissions.allowInput) return;
  const btn = e.button === 2 ? 'Right' : e.button === 1 ? 'Middle' : 'Left';
  sendSession({ type: 'Input', event: { type: 'MouseButton', button: btn, pressed: false, xNorm: session.cursorX, yNorm: session.cursorY, monitorIndex: session.activeMonitor } });
});
canvas.addEventListener('contextmenu', (e) => e.preventDefault());

function sendClick(button) {
  if (!session) return;
  sendSession({ type: 'Input', event: { type: 'MouseButton', button, pressed: true, xNorm: session.cursorX, yNorm: session.cursorY, monitorIndex: session.activeMonitor } });
  sendSession({ type: 'Input', event: { type: 'MouseButton', button, pressed: false, xNorm: session.cursorX, yNorm: session.cursorY, monitorIndex: session.activeMonitor } });
}

function sendVk(vk, extended = false) {
  sendSession({ type: 'Input', event: { type: 'Key', vk, scanCode: 0, extended, pressed: true } });
  sendSession({ type: 'Input', event: { type: 'Key', vk, scanCode: 0, extended, pressed: false } });
}

// ---------------- UI Events ----------------
connectForm.onsubmit = (e) => {
  e.preventDefault();
  const pid = parsePeerId(remoteIdInput.value);
  if (!pid) {
    showConnectError('Please enter a valid 9-digit DeskControl ID.');
    return;
  }
  startConnect(pid);
};

refreshPresenceBtn.onclick = checkRecentPresence;
cancelConnectBtn.onclick = () => {
  userDisconnected = true;
  pendingAutoResume = null;
  teardownSession(null);
};
disconnectBtn.onclick = () => {
  userDisconnected = true;
  pendingAutoResume = null;
  teardownSession(null);
};

document.addEventListener('visibilitychange', () => {
  if (document.visibilityState !== 'visible') return;
  if (session) {
    requestWakeLock();
    if (!ws || ws.readyState === WebSocket.CLOSED || ws.readyState === WebSocket.CLOSING) {
      pendingAutoResume = session.targetId;
      connectRelay();
    } else if (session.connected && relayOnline) {
      if (!session.decoder || session.decoder.state === 'closed') {
        initVideoDecoder();
      }
      sendSession({ type: 'RequestKeyframe' });
    }
  } else if (!relayOnline && (!ws || ws.readyState === WebSocket.CLOSED)) {
    connectRelay();
  }
});

togglePwBtn.onclick = () => {
  const isPw = remotePwInput.type === 'password';
  remotePwInput.type = isPw ? 'text' : 'password';
  togglePwBtn.textContent = isPw ? 'Hide' : 'Show';
};

moreBtn.onclick = () => {
  morePopover.classList.toggle('hidden');
  moreBtn.classList.toggle('active', !morePopover.classList.contains('hidden'));
};

keysToggleBtn.onclick = () => {
  mobileKeysBar.classList.toggle('hidden');
  keysToggleBtn.classList.toggle('active', !mobileKeysBar.classList.contains('hidden'));
};

hideBarBtn.onclick = () => {
  viewerToolbar.classList.add('hidden');
  morePopover.classList.add('hidden');
  moreBtn.classList.remove('active');
  showBarBtn.classList.remove('hidden');
};

showBarBtn.onclick = () => {
  showBarBtn.classList.add('hidden');
  viewerToolbar.classList.remove('hidden');
};

modeBtn.onclick = () => {
  if (!session) return;
  session.touchpadMode = !session.touchpadMode;
  modeBtn.textContent = session.touchpadMode ? 'Touchpad' : 'Direct';
};

monitorSelect.onchange = () => {
  if (!session) return;
  session.activeMonitor = Number(monitorSelect.value);
  sendSession({ type: 'SelectMonitor', monitorIndex: session.activeMonitor });
};

qualitySelect.onchange = () => {
  if (!session || !session.connected) return;
  const preset = qualitySelect.value;
  const map = { Auto: [0, 0], High: [12000, 60], Balanced: [4500, 30], LowBandwidth: [1200, 15] };
  const [kbps, fps] = map[preset] || [0, 0];
  sendSession({
    type: 'QualityFeedback',
    rttMs: session.lastRtt || 0,
    decodeFps: 0,
    targetBitrateKbps: kbps,
    targetFps: fps,
  });
  sendSession({ type: 'RequestKeyframe' });
};

zoomResetBtn.onclick = () => {
  if (!session) return;
  session.viewScale = 1;
  applyCanvasTransform();
};

// ---------------- Remote File Manager ----------------
function requestRemoteDir(path) {
  if (!session || !session.connected) return;
  sendSession({ type: 'File', file: { type: 'ListDirRequest', reqId: session.nextListReqId++, path } });
}

function formatBytes(n) {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

function handleFileMessage(f) {
  if (!session) return;
  if (f.type === 'ListDirResponse') {
    session.remoteDir = f.currentPath || '';
    session.remoteEntries = f.entries || [];
    filesPathEl.textContent = session.remoteDir || 'Drives';
    if (f.error) {
      filesStatusEl.textContent = /disabled/i.test(f.error)
        ? `Error: ${f.error} — กด Disconnect แล้วเชื่อมต่อใหม่ (แอปเวอร์ชันเก่าอาจไม่ได้ขอสิทธิ์ไฟล์) หรือให้เครื่องปลายทางติ๊ก Allow file transfer ตอนกด Accept`
        : `Error: ${f.error}`;
    } else {
      filesStatusEl.textContent = 'Tap a folder to open, or Download a file.';
    }
    renderRemoteFiles();
  } else if (f.type === 'QueryResume') {
    // Host queries whether viewer already has a partial download; PWA starts fresh at offset 0.
    sendSession({
      type: 'File',
      file: {
        type: 'ResumeStatus',
        transferId: f.transferId,
        existingOffset: 0,
        accepted: true,
        error: null,
      },
    });
  } else if (f.type === 'Offer' && f.direction === 'HostToViewer') {
    session.downloads.set(f.transferId, { fileName: f.fileName, totalSize: f.totalSize, chunks: [], received: 0 });
    filesStatusEl.textContent = `Downloading ${f.fileName}...`;
  } else if (f.type === 'Chunk') {
    const dl = session.downloads.get(f.transferId);
    if (dl) {
      dl.chunks.push(f.data);
      dl.received += f.data.length;
      const pct = dl.totalSize ? Math.round((dl.received * 100) / dl.totalSize) : 100;
      filesStatusEl.textContent = `Downloading ${dl.fileName}: ${pct}%`;
      sendSession({ type: 'File', file: { type: 'ChunkAck', transferId: f.transferId, ackedOffset: dl.received } });
    }
  } else if (f.type === 'Complete') {
    const dl = session.downloads.get(f.transferId);
    if (dl) {
      const blob = new Blob(dl.chunks);
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = dl.fileName;
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 5000);
      session.downloads.delete(f.transferId);
      filesStatusEl.textContent = `Saved ${dl.fileName} to Downloads.`;
    }
  } else if (f.type === 'Cancel') {
    session.downloads.delete(f.transferId);
    filesStatusEl.textContent = `Transfer cancelled: ${f.reason}`;
  }
}

function renderRemoteFiles() {
  if (!session) return;
  filesListEl.innerHTML = '';
  for (const ent of session.remoteEntries) {
    const row = document.createElement('div');
    row.className = 'file-row';
    row.innerHTML = `
      <div class="file-row-left">
        <span class="file-badge ${ent.isDir ? 'dir' : ''}">${ent.isDir ? 'DIR' : 'FILE'}</span>
        <span class="file-name">${escapeHtml(ent.name)}</span>
      </div>
      ${ent.isDir
        ? '<button type="button" class="btn-ghost-sm">Open</button>'
        : `<button type="button" class="btn-primary-sm">${formatBytes(ent.size)} ↓</button>`}
    `;
    row.querySelector('button').onclick = () => {
      if (ent.isDir) {
        requestRemoteDir(ent.fullPath);
      } else {
        const tid = session.nextTransferId++;
        sendSession({
          type: 'File',
          file: { type: 'DownloadRequest', transferId: tid, remotePath: ent.fullPath, localTargetPath: ent.name },
        });
        filesStatusEl.textContent = `Requesting ${ent.name}...`;
      }
    };
    filesListEl.appendChild(row);
  }
}

filesBtn.onclick = () => {
  if (filesDrawer.classList.contains('hidden')) {
    hideKeyboard();
    closeChat();
    morePopover.classList.add('hidden');
  }
  filesDrawer.classList.toggle('hidden');
  if (!filesDrawer.classList.contains('hidden') && session && session.remoteEntries.length === 0) {
    requestRemoteDir(null);
  }
};
closeFilesBtn.onclick = () => filesDrawer.classList.add('hidden');
filesDrivesBtn.onclick = () => requestRemoteDir(null);
filesRefreshBtn.onclick = () => requestRemoteDir(session?.remoteDir || null);
filesUpBtn.onclick = () => {
  if (!session || !session.remoteDir) return requestRemoteDir(null);
  // macOS/Linux hosts use "/" paths; Windows hosts use "C:\\..." paths.
  if (session.remoteDir.startsWith('/')) {
    const up = session.remoteDir.replace(/\/+$/, '').replace(/\/[^/]*$/, '') || '/';
    return requestRemoteDir(up);
  }
  const parts = session.remoteDir.replace(/[\\/]+$/, '').split(/[\\/]/);
  if (parts.length <= 1) return requestRemoteDir(null);
  parts.pop();
  let up = parts.join('\\');
  if (/^[A-Za-z]:$/.test(up)) up += '\\';
  requestRemoteDir(up);
};

fileUploadInput.onchange = async () => {
  const file = fileUploadInput.files?.[0];
  fileUploadInput.value = '';
  if (!file || !session || !session.connected) return;
  const bytes = new Uint8Array(await file.arrayBuffer());
  const hash = sha256(bytes);
  const tid = session.nextTransferId++;
  const hostSep = session.remoteDir.startsWith('/') ? '/' : '\\';
  const sep = session.remoteDir.endsWith('\\') || session.remoteDir.endsWith('/') ? '' : hostSep;
  const targetPath = session.remoteDir ? `${session.remoteDir}${sep}${file.name}` : file.name;
  filesStatusEl.textContent = `Uploading ${file.name} (${formatBytes(bytes.length)})...`;
  sendSession({
    type: 'File',
    file: {
      type: 'Offer',
      transferId: tid,
      direction: 'ViewerToHost',
      targetPath,
      fileName: file.name,
      totalSize: bytes.length,
      sha256: hash,
      startOffset: 0,
    },
  });
  const CHUNK = 32768;
  for (let off = 0, idx = 0; off < bytes.length; off += CHUNK, idx++) {
    const slice = bytes.subarray(off, Math.min(off + CHUNK, bytes.length));
    sendSession({ type: 'File', file: { type: 'Chunk', transferId: tid, offset: off, data: slice } });
    if (idx % 16 === 15) await new Promise((r) => setTimeout(r, 2));
  }
  sendSession({ type: 'File', file: { type: 'Complete', transferId: tid, sha256: hash } });
  filesStatusEl.textContent = `Uploaded ${file.name}!`;
  setTimeout(() => requestRemoteDir(session?.remoteDir || null), 600);
};

kbdBtn.onclick = () => {
  // On some mobile browsers the input blurs on touchstart of this button,
  // so treat "blurred a moment ago" as "was open" to make the button a true toggle.
  const wasOpen = kbdOpen || performance.now() - kbdLastBlurAt < 400;
  if (wasOpen) hideKeyboard();
  else showKeyboard();
};

kbdHidePill.onclick = () => hideKeyboard();

kbdInput.addEventListener('blur', () => {
  if (kbdOpen) kbdLastBlurAt = performance.now();
  kbdOpen = false;
  kbdInput.setAttribute('readonly', 'readonly');
  kbdBtn.classList.remove('active');
  updateViewportLayout();
});

dragLockBtn.onclick = () => {
  dragLock = !dragLock;
  dragLockBtn.textContent = dragLock ? 'Drag: ON' : 'Drag: Off';
  dragLockBtn.classList.toggle('active', dragLock);
};

kbdInput.addEventListener('input', () => {
  if (!session || !session.connected || !kbdInput.value) return;
  sendSession({ type: 'Input', event: { type: 'UnicodeText', text: kbdInput.value } });
  kbdInput.value = '';
});

// Hardware keyboard (iPad / Bluetooth) navigation keys -> extended VKs.
const NAV_KEYS = {
  ArrowLeft: 0x25, ArrowUp: 0x26, ArrowRight: 0x27, ArrowDown: 0x28,
  Delete: 0x2E, Home: 0x24, End: 0x23, PageUp: 0x21, PageDown: 0x22, Insert: 0x2D,
};

kbdInput.addEventListener('keydown', (e) => {
  if (!session || !session.connected) return;
  if (e.key === 'Backspace') { sendVk(0x08); e.preventDefault(); }
  else if (e.key === 'Enter') { sendVk(0x0D); e.preventDefault(); }
  else if (e.key === 'Escape') { sendVk(0x1B); e.preventDefault(); }
  else if (e.key === 'Tab') { sendVk(0x09); e.preventDefault(); }
  else if (NAV_KEYS[e.key]) { sendVk(NAV_KEYS[e.key], true); e.preventDefault(); }
});

document.querySelectorAll('.key-chip[data-vk]').forEach((btn) => {
  const vk = Number(btn.dataset.vk);
  const ext = btn.dataset.ext === '1';
  if (btn.dataset.repeat !== '1') {
    btn.onclick = () => {
      if (!session || !session.connected) return;
      sendVk(vk, ext);
    };
    return;
  }
  // Arrows / Bksp / Del / PgUp / PgDn: tap = one press, hold = auto-repeat.
  let delayTimer = null;
  let repeatTimer = null;
  const stop = () => {
    clearTimeout(delayTimer);
    clearInterval(repeatTimer);
    delayTimer = repeatTimer = null;
    btn.classList.remove('active');
  };
  btn.addEventListener('pointerdown', (e) => {
    e.preventDefault();
    if (!session || !session.connected) return;
    stop();
    btn.classList.add('active');
    sendVk(vk, ext);
    delayTimer = setTimeout(() => {
      repeatTimer = setInterval(() => {
        if (!session || !session.connected) { stop(); return; }
        sendVk(vk, ext);
      }, 70);
    }, 400);
  });
  ['pointerup', 'pointercancel', 'pointerleave'].forEach((t) => btn.addEventListener(t, stop));
  btn.addEventListener('contextmenu', (e) => e.preventDefault());
});

function sendCombo(vks) {
  for (const [vk, ext] of vks) {
    sendSession({ type: 'Input', event: { type: 'Key', vk, scanCode: 0, extended: !!ext, pressed: true } });
  }
  for (let i = vks.length - 1; i >= 0; i--) {
    const [vk, ext] = vks[i];
    sendSession({ type: 'Input', event: { type: 'Key', vk, scanCode: 0, extended: !!ext, pressed: false } });
  }
}

document.querySelectorAll('.key-chip[data-combo]').forEach((btn) => {
  btn.onclick = () => {
    if (!session || !session.connected) return;
    const c = btn.dataset.combo;
    if (c === 'ctrl+c') sendCombo([[0x11, false], [0x43, false]]);
    else if (c === 'ctrl+v') sendCombo([[0x11, false], [0x56, false]]);
    else if (c === 'alt+tab') sendCombo([[0x12, false], [0x09, false]]);
    else if (c === 'win+d') sendCombo([[0x5B, true], [0x44, false]]);
    else if (c === 'taskmgr') sendCombo([[0x11, false], [0x10, false], [0x1B, false]]);
  };
});

const audioBtn = document.getElementById('audio-btn');
const blankBtn = document.getElementById('blank-btn');
const blockInputBtn = document.getElementById('block-input-btn');
const toolsDrawer = document.getElementById('tools-drawer');
const toolsOutputEl = document.getElementById('tools-output');
const cmdForm = document.getElementById('cmd-form');
const cmdInput = document.getElementById('cmd-input');

let audioCtx = null;
let audioNextTime = 0;
let fzstdDecompress = null;

async function ensureAudioDecoder() {
  if (!audioCtx) {
    const AC = window.AudioContext || window.webkitAudioContext;
    if (AC) audioCtx = new AC({ sampleRate: 48000 });
  }
  if (audioCtx && audioCtx.state === 'suspended') {
    await audioCtx.resume().catch(() => {});
  }
  if (!fzstdDecompress) {
    try {
      const mod = await import('https://esm.sh/fzstd@0.1.1');
      fzstdDecompress = mod.decompress;
    } catch (_) {
      fzstdDecompress = null;
    }
  }
}

function handleAudioPacket(pkt) {
  if (!session || !session.audioEnabled || !audioCtx || !fzstdDecompress) return;
  try {
    const pcmBytes = fzstdDecompress(pkt.dataZstd);
    const ch = Math.max(1, pkt.channels || 2);
    const samples = Math.floor(pcmBytes.byteLength / (2 * ch));
    if (samples <= 0) return;
    const dv = new DataView(pcmBytes.buffer, pcmBytes.byteOffset, pcmBytes.byteLength);
    const buf = audioCtx.createBuffer(ch, samples, pkt.sampleRate || 48000);
    for (let c = 0; c < ch; c++) {
      const chan = buf.getChannelData(c);
      for (let i = 0; i < samples; i++) {
        chan[i] = dv.getInt16((i * ch + c) * 2, true) / 32768.0;
      }
    }
    const src = audioCtx.createBufferSource();
    src.buffer = buf;
    src.connect(audioCtx.destination);
    const now = audioCtx.currentTime;
    if (audioNextTime < now || audioNextTime > now + 0.3) audioNextTime = now + 0.02;
    src.start(audioNextTime);
    audioNextTime += buf.duration;
  } catch (_) {}
}

audioBtn.onclick = async () => {
  if (!session || !session.connected) return;
  session.audioEnabled = !session.audioEnabled;
  audioBtn.textContent = session.audioEnabled ? 'On' : 'Off';
  audioBtn.classList.toggle('active', session.audioEnabled);
  if (session.audioEnabled) await ensureAudioDecoder();
  sendSession({ type: 'AudioToggle', enabled: session.audioEnabled });
};

blankBtn.onclick = () => {
  if (!session || !session.connected) return;
  session.blankScreen = !session.blankScreen;
  blankBtn.textContent = session.blankScreen ? 'On' : 'Off';
  blankBtn.classList.toggle('active', session.blankScreen);
  sendSession({ type: 'SetBlankScreen', enabled: session.blankScreen });
};

blockInputBtn.onclick = () => {
  if (!session || !session.connected) return;
  session.blockInput = !session.blockInput;
  blockInputBtn.textContent = session.blockInput ? 'On' : 'Off';
  blockInputBtn.classList.toggle('active', session.blockInput);
  sendSession({ type: 'SetBlockRemoteInput', enabled: session.blockInput });
};

function openToolsDrawer() {
  hideKeyboard();
  closeChat();
  filesDrawer.classList.add('hidden');
  morePopover.classList.add('hidden');
  toolsDrawer.classList.remove('hidden');
}

document.getElementById('open-cmd-btn').onclick = () => openToolsDrawer();
document.getElementById('open-ocr-btn').onclick = () => {
  openToolsDrawer();
  runOcr();
};
document.getElementById('close-tools-btn').onclick = () => toolsDrawer.classList.add('hidden');
document.getElementById('tools-copy-btn').onclick = () => {
  navigator.clipboard?.writeText(toolsOutputEl.textContent || '').catch(() => {});
};
document.getElementById('run-ocr-btn').onclick = () => runOcr();

function runOcr() {
  if (!session || !session.connected) return;
  toolsOutputEl.textContent = 'Running Windows OCR on current monitor...';
  sendSession({
    type: 'OcrRequest',
    reqId: session.nextToolReqId++,
    monitorIndex: session.activeMonitor || 0,
    xNorm: 0, yNorm: 0, wNorm: 1, hNorm: 1,
  });
}

function runQuickCmd(cmd) {
  if (!session || !session.connected || !cmd.trim()) return;
  toolsOutputEl.textContent = `Running: ${cmd}...`;
  sendSession({
    type: 'ExecCommand',
    reqId: session.nextToolReqId++,
    command: cmd.trim(),
  });
}

toolsDrawer.querySelectorAll('[data-cmd]').forEach((btn) => {
  btn.onclick = () => runQuickCmd(btn.dataset.cmd);
});

cmdForm.onsubmit = (e) => {
  e.preventDefault();
  const cmd = cmdInput.value.trim();
  if (!cmd) return;
  cmdInput.value = '';
  runQuickCmd(cmd);
};

document.getElementById('cad-btn').onclick = () => {
  if (session && session.connected) sendSession({ type: 'SendCtrlAltDel' });
};
document.getElementById('right-click-btn').onclick = () => {
  if (session && session.connected) sendClick('Right');
};

chatBtn.onclick = () => {
  if (chatDrawer.classList.contains('hidden')) openChat();
  else closeChat();
};
closeChatBtn.onclick = () => closeChat();

function openChat() {
  hideKeyboard();
  filesDrawer.classList.add('hidden');
  morePopover.classList.add('hidden');
  chatDrawer.classList.remove('hidden');
  chatBtn.classList.add('active');
  if (session) {
    session.unreadChat = 0;
    chatBtn.textContent = '💬';
  }
  chatMessagesEl.scrollTop = chatMessagesEl.scrollHeight;
  updateViewportLayout();
}

function closeChat() {
  if (document.activeElement === chatInput) chatInput.blur();
  chatDrawer.classList.add('hidden');
  chatDrawer.classList.remove('kbd-open');
  chatBtn.classList.remove('active');
  updateViewportLayout();
}

chatInput.addEventListener('focus', () => setTimeout(updateViewportLayout, 50));
chatInput.addEventListener('blur', () => setTimeout(updateViewportLayout, 50));
chatInput.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') closeChat();
});

chatForm.onsubmit = (e) => {
  e.preventDefault();
  const txt = chatInput.value.trim();
  if (!txt || !session || !session.connected) return;
  const chat = { id: session.nextChatId++, senderName: 'Mobile PWA', text: txt, timestampMs: Date.now() };
  appendChatBubble(chat, true);
  sendSession({ type: 'Chat', chat });
  chatInput.value = '';
};

function appendChatBubble(chat, isOwn) {
  const div = document.createElement('div');
  div.className = `bubble ${isOwn ? 'own' : 'remote'}`;
  const t = new Date(chat.timestampMs).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  div.innerHTML = `<div class="bubble-meta">${escapeHtml(chat.senderName)} · ${t}</div><div>${escapeHtml(chat.text)}</div>`;
  chatMessagesEl.appendChild(div);
  chatMessagesEl.scrollTop = chatMessagesEl.scrollHeight;
}

// ---------------- Soft keyboard + visual viewport handling ----------------
const gestureHint = document.getElementById('gesture-hint');
const GESTURE_HINT_KEY = 'deskcontrol_pwa_gesture_hint_v1';

function showKeyboard() {
  if (!session || !session.connected) return;
  kbdInput.removeAttribute('readonly');
  kbdInput.value = '';
  kbdInput.focus({ preventScroll: true });
  kbdOpen = true;
  kbdBtn.classList.add('active');
  updateViewportLayout();
}

// Reliably dismisses the soft keyboard on iOS/Android: marking the input
// readonly before blurring stops the OS from re-opening it on the next touch.
function hideKeyboard() {
  kbdOpen = false;
  kbdInput.setAttribute('readonly', 'readonly');
  kbdInput.blur();
  const ae = document.activeElement;
  if (ae && ae !== document.body && typeof ae.blur === 'function') ae.blur();
  kbdBtn.classList.remove('active');
  updateViewportLayout();
}

function updateViewportLayout() {
  const vv = window.visualViewport;
  const vvTop = vv ? vv.offsetTop : 0;
  const vvH = vv ? vv.height : window.innerHeight;
  document.documentElement.style.setProperty('--vv-top', `${vvTop}px`);
  document.documentElement.style.setProperty('--vv-h', `${vvH}px`);
  const keyboardUp = vvH < window.innerHeight - 120;
  const chatTyping = document.activeElement === chatInput;
  chatDrawer.classList.toggle('kbd-open', !chatDrawer.classList.contains('hidden') && (chatTyping || keyboardUp));
  if (kbdHidePill) kbdHidePill.classList.toggle('hidden', !(kbdOpen && keyboardUp));
}

if (window.visualViewport) {
  window.visualViewport.addEventListener('resize', updateViewportLayout);
  window.visualViewport.addEventListener('scroll', updateViewportLayout);
}
window.addEventListener('resize', updateViewportLayout);

function maybeShowGestureHint() {
  if (localStorage.getItem(GESTURE_HINT_KEY)) return;
  gestureHint.classList.remove('hidden');
}
document.getElementById('gesture-hint-ok').onclick = () => {
  gestureHint.classList.add('hidden');
  localStorage.setItem(GESTURE_HINT_KEY, '1');
};

function haptic(ms = 12) {
  try { if (navigator.vibrate) navigator.vibrate(ms); } catch (_) { /* ignore */ }
}

// Initialized at bottom of file after all DOM refs are declared

// ---------------- Account Login & Cloud Address Book Sync ----------------
const ACC_STORAGE_KEY = 'deskcontrol_pwa_account_v1';
const accBadge = document.getElementById('account-badge');
const accLoggedOutEl = document.getElementById('account-logged-out');
const accLoggedInEl = document.getElementById('account-logged-in');
const accUserEl = document.getElementById('acc-user');
const accPassEl = document.getElementById('acc-pass');
const accWelcomeEl = document.getElementById('acc-welcome');
const accStatusEl = document.getElementById('acc-status');
const cloudSectionEl = document.getElementById('cloud-section');
const cloudDevicesList = document.getElementById('cloud-devices-list');
const tabControl = document.getElementById('tab-control');
const tabAccount = document.getElementById('tab-account');
const navControlBtn = document.getElementById('nav-control-btn');
const navAccountBtn = document.getElementById('nav-account-btn');

function switchHomeTab(tab) {
  const isControl = tab === 'control';
  tabControl.classList.toggle('hidden', !isControl);
  tabAccount.classList.toggle('hidden', isControl);
  navControlBtn.classList.toggle('active', isControl);
  navAccountBtn.classList.toggle('active', !isControl);
}
navControlBtn.onclick = () => switchHomeTab('control');
navAccountBtn.onclick = () => switchHomeTab('account');

if (totpChallengeForm) {
  totpChallengeForm.onsubmit = (e) => {
    e.preventDefault();
    const code = (totpChallengeInput?.value || '').trim();
    if (!code || !session) return;
    totpChallengeForm.classList.add('hidden');
    overlayStageEl.textContent = 'Verifying 2FA code...';
    sendSession({ type: 'TotpResponse', code });
  };
}

let cloudAccount = null;

function loadAccount() {
  try {
    cloudAccount = JSON.parse(localStorage.getItem(ACC_STORAGE_KEY) || 'null');
  } catch { cloudAccount = null; }
}

function saveAccount(acc) {
  cloudAccount = acc;
  if (acc) localStorage.setItem(ACC_STORAGE_KEY, JSON.stringify(acc));
  else localStorage.removeItem(ACC_STORAGE_KEY);
}

function renderAccountUi() {
  if (cloudAccount && cloudAccount.token) {
    accBadge.textContent = cloudAccount.username;
    accLoggedOutEl.classList.add('hidden');
    accLoggedInEl.classList.remove('hidden');
    if (cloudSectionEl) cloudSectionEl.classList.remove('hidden');
    accWelcomeEl.textContent = `Signed in as ${cloudAccount.username}`;
    renderCloudDevices(cloudAccount.devices || []);
  } else {
    accBadge.textContent = 'Guest';
    accLoggedOutEl.classList.remove('hidden');
    accLoggedInEl.classList.add('hidden');
    if (cloudSectionEl) cloudSectionEl.classList.add('hidden');
    accWelcomeEl.textContent = 'Sign in to sync devices';
  }
}

function renderCloudDevices(devices) {
  cloudDevicesList.innerHTML = '';
  if (!devices.length) {
    cloudDevicesList.innerHTML = '<p class="empty-note">No synced devices yet. Connect to a PC to save it.</p>';
    return;
  }
  for (const d of devices) {
    const pid = parseInt(d.peer_id, 10);
    const row = document.createElement('div');
    row.className = 'device-item';
    row.innerHTML = `
      <div class="dev-meta">
        <div class="dev-name">${escapeHtml(d.alias || formatPeerId(pid))}</div>
        <div class="dev-sub">${formatPeerId(pid)}</div>
      </div>
      <div style="display:flex;gap:6px;">
        <button type="button" class="btn-primary-sm connect-cloud">Connect</button>
        <button type="button" class="btn-ghost-sm del-cloud">✕</button>
      </div>
    `;
    row.querySelector('.connect-cloud').onclick = () => {
      switchHomeTab('control');
      remoteIdInput.value = formatPeerId(pid);
      const saved = loadSavedCreds()[String(pid)];
      if (saved) {
        remotePwInput.value = saved.password || '';
        unattendedChk.checked = !!saved.unattended;
      }
      startConnect(pid);
    };
    row.querySelector('.del-cloud').onclick = async () => {
      if (!cloudAccount?.token) return;
      try {
        const res = await fetch(`/api/devices?peer_id=${encodeURIComponent(d.peer_id)}`, {
          method: 'DELETE',
          headers: { Authorization: `Bearer ${cloudAccount.token}` },
        });
        const data = await res.json();
        if (res.ok && data.devices) {
          cloudAccount.devices = data.devices;
          saveAccount(cloudAccount);
          renderCloudDevices(cloudAccount.devices);
        }
      } catch (_) {}
    };
    cloudDevicesList.appendChild(row);
  }
}

async function authAccount(endpoint) {
  const username = accUserEl.value.trim();
  const password = accPassEl.value;
  if (!username || !password) {
    accStatusEl.textContent = 'Enter username and password.';
    return;
  }
  accStatusEl.textContent = 'Signing in...';
  try {
    const res = await fetch(endpoint, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ username, password }),
    });
    const data = await res.json();
    if (!res.ok) {
      accStatusEl.textContent = data.error || 'Authentication failed';
      return;
    }
    saveAccount({ token: data.token, username: data.username, devices: data.devices || [] });
    accPassEl.value = '';
    accStatusEl.textContent = `Welcome, ${data.username}!`;
    renderAccountUi();
  } catch (e) {
    accStatusEl.textContent = `Network error: ${e.message}`;
  }
}

async function syncCloudDevices() {
  if (!cloudAccount?.token) return;
  accStatusEl.textContent = 'Syncing...';
  try {
    const res = await fetch('/api/devices', {
      headers: { Authorization: `Bearer ${cloudAccount.token}` },
    });
    const data = await res.json();
    if (!res.ok) {
      if (res.status === 401) { saveAccount(null); renderAccountUi(); }
      accStatusEl.textContent = data.error || 'Sync failed';
      return;
    }
    cloudAccount.devices = data.devices || [];
    saveAccount(cloudAccount);
    renderCloudDevices(cloudAccount.devices);
    accStatusEl.textContent = `Synced ${cloudAccount.devices.length} devices.`;
  } catch (e) {
    accStatusEl.textContent = `Sync error: ${e.message}`;
  }
}

async function saveDeviceToCloud(peerId, alias, fingerprint) {
  if (!cloudAccount?.token) return;
  try {
    const res = await fetch('/api/devices', {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${cloudAccount.token}`,
      },
      body: JSON.stringify({
        peer_id: String(peerId),
        alias: alias || '',
        mac_address: '',
        fingerprint: fingerprint || '',
      }),
    });
    const data = await res.json();
    if (res.ok && data.devices) {
      cloudAccount.devices = data.devices;
      saveAccount(cloudAccount);
      renderCloudDevices(cloudAccount.devices);
    }
  } catch (_) {}
}

function initAccountUi() {
  loadAccount();
  renderAccountUi();
  if (cloudAccount?.token) syncCloudDevices();
  document.getElementById('acc-login-btn').onclick = () => authAccount('/api/login');
  document.getElementById('acc-reg-btn').onclick = () => authAccount('/api/register');
  document.getElementById('acc-sync-btn').onclick = () => syncCloudDevices();
  document.getElementById('acc-logout-btn').onclick = () => {
    saveAccount(null);
    accStatusEl.textContent = 'Logged out.';
    renderAccountUi();
  };
}

renderRecent();
initAccountUi();
connectRelay();
