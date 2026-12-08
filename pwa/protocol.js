// Exact bincode (fixint, little-endian) + 2-byte big-endian version framing matching rdesk-core.

export const PROTOCOL_VERSION = 1;
const te = new TextEncoder();
const td = new TextDecoder();

export class BincodeWriter {
  constructor(initialSize = 256) {
    this.buf = new Uint8Array(initialSize);
    this.dv = new DataView(this.buf.buffer);
    this.pos = 0;
  }
  _ensure(extra) {
    if (this.pos + extra <= this.buf.length) return;
    let next = this.buf.length * 2;
    while (next < this.pos + extra) next *= 2;
    const nb = new Uint8Array(next);
    nb.set(this.buf.subarray(0, this.pos));
    this.buf = nb;
    this.dv = new DataView(this.buf.buffer);
  }
  u8(v) { this._ensure(1); this.buf[this.pos++] = v & 0xff; }
  bool(v) { this.u8(v ? 1 : 0); }
  u16(v) { this._ensure(2); this.dv.setUint16(this.pos, v, true); this.pos += 2; }
  u32(v) { this._ensure(4); this.dv.setUint32(this.pos, v, true); this.pos += 4; }
  i32(v) { this._ensure(4); this.dv.setInt32(this.pos, v, true); this.pos += 4; }
  u64(v) { this._ensure(8); this.dv.setBigUint64(this.pos, BigInt(v), true); this.pos += 8; }
  f32(v) { this._ensure(4); this.dv.setFloat32(this.pos, v, true); this.pos += 4; }
  fixedBytes(arr) { this._ensure(arr.length); this.buf.set(arr, this.pos); this.pos += arr.length; }
  bytes(arr) { this.u64(arr.length); this.fixedBytes(arr); }
  str(s) { this.bytes(te.encode(s)); }
  optStr(s) { if (s == null) { this.u8(0); } else { this.u8(1); this.str(s); } }
  finish() { return this.buf.slice(0, this.pos); }
}

export class BincodeReader {
  constructor(bytes) {
    this.buf = bytes;
    this.dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    this.pos = 0;
  }
  u8() { return this.buf[this.pos++]; }
  bool() { return this.u8() !== 0; }
  u16() { const v = this.dv.getUint16(this.pos, true); this.pos += 2; return v; }
  u32() { const v = this.dv.getUint32(this.pos, true); this.pos += 4; return v; }
  i32() { const v = this.dv.getInt32(this.pos, true); this.pos += 4; return v; }
  u64() { const v = Number(this.dv.getBigUint64(this.pos, true)); this.pos += 8; return v; }
  i64() { const v = Number(this.dv.getBigInt64(this.pos, true)); this.pos += 8; return v; }
  f32() { const v = this.dv.getFloat32(this.pos, true); this.pos += 4; return v; }
  fixedBytes(n) { const s = this.buf.subarray(this.pos, this.pos + n); this.pos += n; return s; }
  bytes() { return this.fixedBytes(this.u64()); }
  str() { return td.decode(this.bytes()); }
  optStr() { return this.u8() === 0 ? null : this.str(); }
  optU16() { return this.u8() === 0 ? null : this.u16(); }
}

function writeSocketAddr(w, sa) {
  if (sa.kind === 'v4') {
    w.u32(0);
    w.fixedBytes(sa.ip);
    w.u16(sa.port);
  } else {
    w.u32(1);
    w.fixedBytes(sa.ip);
    w.u16(sa.port);
  }
}

function readSocketAddr(r) {
  const v = r.u32();
  if (v === 0) {
    const ip = Array.from(r.fixedBytes(4)).join('.');
    const port = r.u16();
    return `${ip}:${port}`;
  }
  const ipBytes = r.fixedBytes(16);
  const port = r.u16();
  const hex = Array.from(ipBytes).map((b) => b.toString(16).padStart(2, '0')).join('');
  return `[${hex}]:${port}`;
}

function writeDirectCandidates(w, c) {
  const tcp = c?.tcpAddrs || [];
  const udp = c?.udpAddrs || [];
  w.u64(tcp.length);
  for (const a of tcp) writeSocketAddr(w, a);
  w.u64(udp.length);
  for (const a of udp) writeSocketAddr(w, a);
}

function readDirectCandidates(r) {
  const tcpLen = r.u64();
  const tcpAddrs = [];
  for (let i = 0; i < tcpLen; i++) tcpAddrs.push(readSocketAddr(r));
  const udpLen = r.u64();
  const udpAddrs = [];
  for (let i = 0; i < udpLen; i++) udpAddrs.push(readSocketAddr(r));
  return { tcpAddrs, udpAddrs };
}

function readPermissions(r) {
  return {
    allowInput: r.bool(),
    allowClipboard: r.bool(),
    allowFileTransfer: r.bool(),
    allowAudio: r.bool(),
  };
}

function writePermissions(w, p) {
  w.bool(p.allowInput ?? true);
  w.bool(p.allowClipboard ?? true);
  w.bool(p.allowFileTransfer ?? true);
  w.bool(p.allowAudio ?? true);
}

export function encodeVersioned(kind, msg) {
  const w = new BincodeWriter();
  if (kind === 'IdentityProof') {
    w.u32(msg.peerId);
    w.u32(msg.idSalt);
    w.fixedBytes(msg.ed25519Pk);
    w.bytes(msg.signature);
  } else if (kind === 'RelayMessage') {
    switch (msg.type) {
      case 'RegisterPeer':
        w.u32(1);
        w.u32(msg.peerId);
        w.u32(msg.idSalt);
        w.fixedBytes(msg.ed25519Pk);
        w.fixedBytes(msg.x25519Pk);
        w.bytes(msg.signature);
        writeDirectCandidates(w, msg.localCandidates);
        break;
      case 'ConnectRequest':
        w.u32(5);
        w.u64(msg.requestId);
        w.u32(msg.targetId);
        writeDirectCandidates(w, msg.directCandidates);
        break;
      case 'RelayData':
        w.u32(10);
        w.u64(msg.sessionId);
        w.bytes(msg.data);
        break;
      case 'CloseSession':
        w.u32(11);
        w.u64(msg.sessionId);
        w.str(msg.reason || 'closed');
        break;
      case 'Ping':
        w.u32(12);
        w.u64(msg.tsMs);
        break;
      case 'CheckPeers':
        w.u32(14);
        w.u64(msg.peerIds.length);
        for (const pid of msg.peerIds) w.u32(pid);
        break;
      default:
        throw new Error(`Unsupported RelayMessage encode: ${msg.type}`);
    }
  } else if (kind === 'SessionMessage') {
    switch (msg.type) {
      case 'AuthRequest':
        w.u32(0);
        // AuthMode: 0 Attended, 1 Unattended, 2 ShareJoin (password = share code)
        w.u32(msg.mode === 'ShareJoin' ? 2 : msg.mode === 'Unattended' ? 1 : 0);
        w.optStr(msg.password ?? null);
        w.str(msg.clientName || 'Mobile PWA');
        writePermissions(w, msg.requestedPermissions || {});
        w.optStr(msg.totpCode ?? null);
        break;
      case 'Ping':
        w.u32(2);
        w.u64(msg.tsMs);
        break;
      case 'Pong':
        w.u32(3);
        w.u64(msg.tsMs);
        break;
      case 'SelectMonitor':
        w.u32(4);
        w.u32(msg.monitorIndex);
        break;
      case 'RequestKeyframe':
        w.u32(5);
        break;
      case 'QualityFeedback':
        w.u32(6);
        w.u32(msg.rttMs || 0);
        w.f32(msg.decodeFps || 0);
        w.u32(msg.targetBitrateKbps || 0);
        w.u32(msg.targetFps || 0);
        break;
      case 'SetBlockRemoteInput':
        w.u32(8);
        w.bool(!!msg.enabled);
        break;
      case 'SetBlankScreen':
        w.u32(9);
        w.bool(!!msg.enabled);
        break;
      case 'LockHostScreen':
        w.u32(10);
        break;
      case 'SendCtrlAltDel':
        w.u32(12);
        break;
      case 'AudioToggle':
        w.u32(13);
        w.bool(!!msg.enabled);
        break;
      case 'Disconnect':
        w.u32(15);
        w.str(msg.reason || 'viewer disconnected');
        break;
      case 'Input':
        w.u32(17);
        encodeInputEvent(w, msg.event);
        break;
      case 'Clipboard':
        w.u32(18);
        if (msg.payload.type === 'Text') {
          w.u32(0);
          w.u64(msg.payload.seq || 1);
          w.str(msg.payload.text);
        }
        break;
      case 'Chat':
        w.u32(20);
        w.u64(msg.chat.id);
        w.str(msg.chat.senderName);
        w.str(msg.chat.text);
        w.u64(msg.chat.timestampMs);
        break;
      case 'File':
        w.u32(19);
        encodeFileMessage(w, msg.file);
        break;
      case 'ExecCommand':
        w.u32(22);
        w.u64(msg.reqId);
        w.str(msg.command);
        break;
      case 'OcrRequest':
        w.u32(24);
        w.u64(msg.reqId);
        w.u32(msg.monitorIndex || 0);
        w.f32(msg.xNorm ?? 0);
        w.f32(msg.yNorm ?? 0);
        w.f32(msg.wNorm ?? 1);
        w.f32(msg.hNorm ?? 1);
        break;
      case 'TotpResponse':
        w.u32(26);
        w.str(msg.code || '');
        break;
      // ── Shared session (tags 27-37 mirror rdesk-core SessionMessage order) ──
      case 'ShareStart':
        w.u32(27);
        break;
      case 'ShareStop':
        w.u32(28);
        break;
      case 'ShareAdmit':
        w.u32(31);
        w.u64(msg.memberId);
        w.bool(!!msg.admit);
        break;
      case 'ShareSetRole':
        w.u32(32);
        w.u64(msg.memberId);
        w.u32(msg.role === 'Controller' ? 1 : 0);
        break;
      case 'ShareGiveControl':
        w.u32(33);
        if (msg.memberId == null) { w.u8(0); } else { w.u8(1); w.u64(msg.memberId); }
        break;
      case 'ShareKick':
        w.u32(34);
        w.u64(msg.memberId);
        break;
      case 'ShareRequestControl':
        w.u32(35);
        break;
      case 'ShareReleaseControl':
        w.u32(36);
        break;
      default:
        throw new Error(`Unsupported SessionMessage encode: ${msg.type}`);
    }
  }
  const payload = w.finish();
  const framed = new Uint8Array(2 + payload.length);
  new DataView(framed.buffer).setUint16(0, PROTOCOL_VERSION, false);
  framed.set(payload, 2);
  return framed;
}

function encodeInputEvent(w, ev) {
  switch (ev.type) {
    case 'MouseMove':
      w.u32(0);
      w.f32(ev.xNorm);
      w.f32(ev.yNorm);
      w.u32(ev.monitorIndex || 0);
      break;
    case 'MouseButton': {
      w.u32(1);
      const btnIdx = { Left: 0, Right: 1, Middle: 2, X1: 3, X2: 4 }[ev.button] ?? 0;
      w.u32(btnIdx);
      w.bool(ev.pressed);
      w.f32(ev.xNorm);
      w.f32(ev.yNorm);
      w.u32(ev.monitorIndex || 0);
      break;
    }
    case 'MouseWheel':
      w.u32(2);
      w.i32(ev.deltaX || 0);
      w.i32(ev.deltaY || 0);
      break;
    case 'Key':
      w.u32(3);
      w.u16(ev.vk);
      w.u16(ev.scanCode || 0);
      w.bool(!!ev.extended);
      w.bool(!!ev.pressed);
      break;
    case 'UnicodeText':
      w.u32(4);
      w.str(ev.text);
      break;
    case 'ReleaseAllModifiers':
      w.u32(5);
      break;
  }
}

export function decodeVersioned(kind, bytes) {
  if (bytes.length < 2) throw new Error('Frame too short');
  const ver = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint16(0, false);
  if (ver !== PROTOCOL_VERSION) throw new Error(`Unsupported version ${ver}`);
  const r = new BincodeReader(bytes.subarray(2));

  if (kind === 'IdentityProof') {
    return {
      peerId: r.u32(),
      idSalt: r.u32(),
      ed25519Pk: new Uint8Array(r.fixedBytes(32)),
      signature: new Uint8Array(r.bytes()),
    };
  }

  if (kind === 'RelayMessage') {
    const tag = r.u32();
    switch (tag) {
      case 0: // ServerChallenge
        return { type: 'ServerChallenge', nonce: new Uint8Array(r.fixedBytes(32)), udpPort: r.optU16() };
      case 2: // Registered
        return { type: 'Registered', peerId: r.u32(), observedAddr: r.u8() === 0 ? null : readSocketAddr(r) };
      case 3: // RegistrationError
        return { type: 'RegistrationError', reason: r.str() };
      case 7: // ConnectAck
        return {
          type: 'ConnectAck',
          requestId: r.u64(),
          sessionId: r.u64(),
          targetId: r.u32(),
          targetEd25519Pk: new Uint8Array(r.fixedBytes(32)),
          directCandidates: readDirectCandidates(r),
        };
      case 9: { // ConnectError
        const requestId = r.u64();
        const rTag = r.u32();
        const reasons = ['Peer offline', 'Rate limited', 'Invalid target', 'Internal error'];
        return { type: 'ConnectError', requestId, reason: reasons[rTag] || `Error #${rTag}` };
      }
      case 10: // RelayData
        return { type: 'RelayData', sessionId: r.u64(), data: new Uint8Array(r.bytes()) };
      case 11: // CloseSession
        return { type: 'CloseSession', sessionId: r.u64(), reason: r.str() };
      case 13: // Pong
        return { type: 'Pong', tsMs: r.u64() };
      case 15: { // PeersStatus
        const len = r.u64();
        const online = [];
        for (let i = 0; i < len; i++) online.push(r.u32());
        return { type: 'PeersStatus', online };
      }
      default:
        return { type: 'Unknown', tag };
    }
  }

  if (kind === 'SessionMessage') {
    const tag = r.u32();
    switch (tag) {
      case 1: { // AuthStatusUpdate
        const stTag = r.u32();
        let status = { type: 'Accepted' };
        if (stTag === 0) status = { type: 'WaitingHostConsent' };
        else if (stTag === 1) status = { type: 'Accepted' };
        else if (stTag === 2) status = { type: 'Denied', reason: r.str() };
        else if (stTag === 3) status = { type: 'InvalidCredentials', retryAfterSecs: r.u32() };
        else if (stTag === 4) status = { type: 'RateLimited', retryAfterSecs: r.u32() };
        else if (stTag === 5) status = { type: 'TotpRequired' };
        const permissions = readPermissions(r);
        const monCount = r.u64();
        const monitors = [];
        for (let i = 0; i < monCount; i++) {
          monitors.push({
            index: r.u32(), name: r.str(), x: r.i32(), y: r.i32(),
            width: r.u32(), height: r.u32(), isPrimary: r.bool(),
          });
        }
        const hostName = r.str();
        const hostOs = r.str();
        return { type: 'AuthStatusUpdate', status, permissions, monitors, hostName, hostOs };
      }
      case 2:
        return { type: 'Ping', tsMs: r.u64() };
      case 3:
        return { type: 'Pong', tsMs: r.u64() };
      case 14:
        return { type: 'PermissionsUpdated', permissions: readPermissions(r) };
      case 15:
        return { type: 'Disconnect', reason: r.str() };
      case 16: { // VideoFrame
        const monitorIndex = r.u32();
        const width = r.u32();
        const height = r.u32();
        const codecTag = r.u32();
        const codec = ['H264AnnexB', 'Vp8', 'BgraZstd'][codecTag] || 'Unknown';
        const isKeyframe = r.bool();
        const timestampMs = r.u64();
        const seq = r.u64();
        const data = new Uint8Array(r.bytes());
        return { type: 'VideoFrame', packet: { monitorIndex, width, height, codec, isKeyframe, timestampMs, seq, data } };
      }
      case 18: { // Clipboard
        const cTag = r.u32();
        if (cTag === 0) return { type: 'Clipboard', payload: { type: 'Text', seq: r.u64(), text: r.str() } };
        return { type: 'Clipboard', payload: { type: 'ImagePng' } };
      }
      case 19: // File
        return { type: 'File', file: decodeFileMessage(r) };
      case 20: // Chat
        return { type: 'Chat', chat: { id: r.u64(), senderName: r.str(), text: r.str(), timestampMs: r.u64() } };
      case 21: // Audio
        return {
          type: 'Audio',
          packet: {
            sampleRate: r.u32(),
            channels: r.u16(),
            timestampMs: r.u64(),
            dataZstd: new Uint8Array(r.bytes()),
          },
        };
      case 23: // ExecCommandOutput
        return {
          type: 'ExecCommandOutput',
          reqId: r.u64(),
          stdout: r.str(),
          stderr: r.str(),
          exitCode: r.i32(),
          error: r.optStr(),
        };
      case 25: // OcrResult
        return {
          type: 'OcrResult',
          reqId: r.u64(),
          text: r.str(),
          error: r.optStr(),
        };
      case 29: // ShareInfo
        return { type: 'ShareInfo', shareCode: r.str() };
      case 30: // ShareJoinRequest
        return { type: 'ShareJoinRequest', memberId: r.u64(), name: r.str(), peerId: r.str() };
      case 37: { // ShareState
        const active = r.bool();
        const ownerName = r.str();
        const you = r.u64();
        const controller = r.u8() === 0 ? null : r.u64();
        const n = r.u64();
        const members = [];
        for (let i = 0; i < n; i++) {
          members.push({
            memberId: r.u64(),
            name: r.str(),
            peerId: r.str(),
            role: r.u32() === 1 ? 'Controller' : 'Viewer',
            admitted: r.bool(),
            wantsControl: r.bool(),
          });
        }
        return { type: 'ShareState', active, ownerName, you, controller, members };
      }
      default:
        return { type: 'Other', tag };
    }
  }
  throw new Error(`Unknown kind ${kind}`);
}

function encodeFileMessage(w, f) {
  switch (f.type) {
    case 'ListDirRequest':
      w.u32(0);
      w.u64(f.reqId);
      w.optStr(f.path ?? null);
      break;
    case 'ResumeStatus':
      w.u32(3);
      w.u64(f.transferId);
      w.u64(f.existingOffset || 0);
      w.bool(f.accepted !== false);
      w.optStr(f.error ?? null);
      break;
    case 'Offer':
      w.u32(4);
      w.u64(f.transferId);
      w.u32(f.direction === 'HostToViewer' ? 1 : 0);
      w.str(f.targetPath);
      w.str(f.fileName);
      w.u64(f.totalSize);
      w.fixedBytes(f.sha256);
      w.u64(f.startOffset || 0);
      break;
    case 'DownloadRequest':
      w.u32(5);
      w.u64(f.transferId);
      w.str(f.remotePath);
      w.str(f.localTargetPath);
      break;
    case 'Chunk':
      w.u32(6);
      w.u64(f.transferId);
      w.u64(f.offset);
      w.bytes(f.data);
      break;
    case 'ChunkAck':
      w.u32(7);
      w.u64(f.transferId);
      w.u64(f.ackedOffset);
      break;
    case 'Complete':
      w.u32(8);
      w.u64(f.transferId);
      w.fixedBytes(f.sha256);
      break;
    case 'Cancel':
      w.u32(9);
      w.u64(f.transferId);
      w.str(f.reason || 'cancelled');
      break;
    default:
      throw new Error(`Unsupported FileMessage encode: ${f.type}`);
  }
}

function decodeFileMessage(r) {
  const tag = r.u32();
  switch (tag) {
    case 1: { // ListDirResponse
      const reqId = r.u64();
      const currentPath = r.str();
      const len = r.u64();
      const entries = [];
      for (let i = 0; i < len; i++) {
        entries.push({
          name: r.str(),
          fullPath: r.str(),
          isDir: r.bool(),
          size: r.u64(),
          modifiedUnixSecs: r.i64(),
        });
      }
      const error = r.optStr();
      return { type: 'ListDirResponse', reqId, currentPath, entries, error };
    }
    case 2: // QueryResume
      return {
        type: 'QueryResume',
        transferId: r.u64(),
        direction: r.u32() === 1 ? 'HostToViewer' : 'ViewerToHost',
        targetPath: r.str(),
        totalSize: r.u64(),
        sha256: new Uint8Array(r.fixedBytes(32)),
      };
    case 4: // Offer
      return {
        type: 'Offer',
        transferId: r.u64(),
        direction: r.u32() === 1 ? 'HostToViewer' : 'ViewerToHost',
        targetPath: r.str(),
        fileName: r.str(),
        totalSize: r.u64(),
        sha256: new Uint8Array(r.fixedBytes(32)),
        startOffset: r.u64(),
      };
    case 6: // Chunk
      return {
        type: 'Chunk',
        transferId: r.u64(),
        offset: r.u64(),
        data: new Uint8Array(r.bytes()),
      };
    case 7: // ChunkAck
      return { type: 'ChunkAck', transferId: r.u64(), ackedOffset: r.u64() };
    case 8: // Complete
      return { type: 'Complete', transferId: r.u64(), sha256: new Uint8Array(r.fixedBytes(32)) };
    case 9: // Cancel
      return { type: 'Cancel', transferId: r.u64(), reason: r.str() };
    default:
      return { type: 'Other', tag };
  }
}
