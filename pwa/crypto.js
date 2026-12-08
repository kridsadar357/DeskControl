// Pure-JS cryptographic primitives for DeskControl PWA:
// SHA-256, SHA-512, BLAKE2s, ChaCha20-Poly1305, X25519, Ed25519,
// and Noise_XX_25519_ChaChaPoly_BLAKE2s matching rdesk-core (snow).

const te = new TextEncoder();

export function concatBytes(...arrays) {
  let total = 0;
  for (const a of arrays) total += a.length;
  const out = new Uint8Array(total);
  let off = 0;
  for (const a of arrays) {
    out.set(a, off);
    off += a.length;
  }
  return out;
}

export function randomBytes(n) {
  const out = new Uint8Array(n);
  crypto.getRandomValues(out);
  return out;
}

// ---------------- SHA-256 ----------------
const SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

const rotr32 = (x, n) => (x >>> n) | (x << (32 - n));

export function sha256(msg) {
  const len = msg.length;
  const bitLen = len * 8;
  const padLen = ((len + 9 + 63) & ~63);
  const buf = new Uint8Array(padLen);
  buf.set(msg);
  buf[len] = 0x80;
  const dv = new DataView(buf.buffer);
  dv.setUint32(padLen - 8, Math.floor(bitLen / 0x100000000), false);
  dv.setUint32(padLen - 4, bitLen >>> 0, false);

  const H = new Uint32Array([
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
    0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
  ]);
  const W = new Uint32Array(64);
  for (let i = 0; i < padLen; i += 64) {
    for (let t = 0; t < 16; t++) W[t] = dv.getUint32(i + t * 4, false);
    for (let t = 16; t < 64; t++) {
      const s0 = rotr32(W[t - 15], 7) ^ rotr32(W[t - 15], 18) ^ (W[t - 15] >>> 3);
      const s1 = rotr32(W[t - 2], 17) ^ rotr32(W[t - 2], 19) ^ (W[t - 2] >>> 10);
      W[t] = (W[t - 16] + s0 + W[t - 7] + s1) >>> 0;
    }
    let [a, b, c, d, e, f, g, h] = H;
    for (let t = 0; t < 64; t++) {
      const S1 = rotr32(e, 6) ^ rotr32(e, 11) ^ rotr32(e, 25);
      const ch = (e & f) ^ (~e & g);
      const temp1 = (h + S1 + ch + SHA256_K[t] + W[t]) >>> 0;
      const S0 = rotr32(a, 2) ^ rotr32(a, 13) ^ rotr32(a, 22);
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const temp2 = (S0 + maj) >>> 0;
      h = g; g = f; f = e; e = (d + temp1) >>> 0;
      d = c; c = b; b = a; a = (temp1 + temp2) >>> 0;
    }
    H[0] = (H[0] + a) >>> 0; H[1] = (H[1] + b) >>> 0;
    H[2] = (H[2] + c) >>> 0; H[3] = (H[3] + d) >>> 0;
    H[4] = (H[4] + e) >>> 0; H[5] = (H[5] + f) >>> 0;
    H[6] = (H[6] + g) >>> 0; H[7] = (H[7] + h) >>> 0;
  }
  const out = new Uint8Array(32);
  const odv = new DataView(out.buffer);
  for (let i = 0; i < 8; i++) odv.setUint32(i * 4, H[i], false);
  return out;
}

// ---------------- SHA-512 (for Ed25519) ----------------
const MASK64 = 0xffffffffffffffffn;
const rotr64 = (x, n) => ((x >> BigInt(n)) | (x << BigInt(64 - n))) & MASK64;
const SHA512_K = [
  0x428a2f98d728ae22n, 0x7137449123ef65cdn, 0xb5c0fbcfec4d3b2fn, 0xe9b5dba58189dbbcn,
  0x3956c25bf348b538n, 0x59f111f1b605d019n, 0x923f82a4af194f9bn, 0xab1c5ed5da6d8118n,
  0xd807aa98a3030242n, 0x12835b0145706fben, 0x243185be4ee4b28cn, 0x550c7dc3d5ffb4e2n,
  0x72be5d74f27b896fn, 0x80deb1fe3b1696b1n, 0x9bdc06a725c71235n, 0xc19bf174cf692694n,
  0xe49b69c19ef14ad2n, 0xefbe4786384f25e3n, 0x0fc19dc68b8cd5b5n, 0x240ca1cc77ac9c65n,
  0x2de92c6f592b0275n, 0x4a7484aa6ea6e483n, 0x5cb0a9dcbd41fbd4n, 0x76f988da831153b5n,
  0x983e5152ee66dfabn, 0xa831c66d2db43210n, 0xb00327c898fb213fn, 0xbf597fc7beef0ee4n,
  0xc6e00bf33da88fc2n, 0xd5a79147930aa725n, 0x06ca6351e003826fn, 0x142929670a0e6e70n,
  0x27b70a8546d22ffcn, 0x2e1b21385c26c926n, 0x4d2c6dfc5ac42aedn, 0x53380d139d95b3dfn,
  0x650a73548baf63den, 0x766a0abb3c77b2a8n, 0x81c2c92e47edaee6n, 0x92722c851482353bn,
  0xa2bfe8a14cf10364n, 0xa81a664bbc423001n, 0xc24b8b70d0f89791n, 0xc76c51a30654be30n,
  0xd192e819d6ef5218n, 0xd69906245565a910n, 0xf40e35855771202an, 0x106aa07032bbd1b8n,
  0x19a4c116b8d2d0c8n, 0x1e376c085141ab53n, 0x2748774cdf8eeb99n, 0x34b0bcb5e19b48a8n,
  0x391c0cb3c5c95a63n, 0x4ed8aa4ae3418acbn, 0x5b9cca4f7763e373n, 0x682e6ff3d6b2b8a3n,
  0x748f82ee5defb2fcn, 0x78a5636f43172f60n, 0x84c87814a1f0ab72n, 0x8cc702081a6439ecn,
  0x90befffa23631e28n, 0xa4506cebde82bde9n, 0xbef9a3f7b2c67915n, 0xc67178f2e372532bn,
  0xca273eceea26619cn, 0xd186b8c721c0c207n, 0xeada7dd6cde0eb1en, 0xf57d4f7fee6ed178n,
  0x06f067aa72176fban, 0x0a637dc5a2c898a6n, 0x113f9804bef90daen, 0x1b710b35131c471bn,
  0x28db77f523047d84n, 0x32caab7b40c72493n, 0x3c9ebe0a15c9bebcn, 0x431d67c49c100d4cn,
  0x4cc5d4becb3e42b6n, 0x597f299cfc657e2an, 0x5fcb6fab3ad6faecn, 0x6c44198c4a475817n,
];

export function sha512(msg) {
  const len = msg.length;
  const padLen = Math.ceil((len + 17) / 128) * 128;
  const buf = new Uint8Array(padLen);
  buf.set(msg);
  buf[len] = 0x80;
  const dv = new DataView(buf.buffer);
  dv.setBigUint64(padLen - 8, BigInt(len) * 8n, false);

  const H = [
    0x6a09e667f3bcc908n, 0xbb67ae8584caa73bn, 0x3c6ef372fe94f82bn, 0xa54ff53a5f1d36f1n,
    0x510e527fade682d1n, 0x9b05688c2b3e6c1fn, 0x1f83d9abfb41bd6bn, 0x5be0cd19137e2179n,
  ];
  const W = new Array(80);
  for (let i = 0; i < padLen; i += 128) {
    for (let t = 0; t < 16; t++) W[t] = dv.getBigUint64(i + t * 8, false);
    for (let t = 16; t < 80; t++) {
      const s0 = rotr64(W[t - 15], 1) ^ rotr64(W[t - 15], 8) ^ (W[t - 15] >> 7n);
      const s1 = rotr64(W[t - 2], 19) ^ rotr64(W[t - 2], 61) ^ (W[t - 2] >> 6n);
      W[t] = (W[t - 16] + s0 + W[t - 7] + s1) & MASK64;
    }
    let [a, b, c, d, e, f, g, h] = H;
    for (let t = 0; t < 80; t++) {
      const S1 = rotr64(e, 14) ^ rotr64(e, 18) ^ rotr64(e, 41);
      const ch = (e & f) ^ ((~e & MASK64) & g);
      const temp1 = (h + S1 + ch + SHA512_K[t] + W[t]) & MASK64;
      const S0 = rotr64(a, 28) ^ rotr64(a, 34) ^ rotr64(a, 39);
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const temp2 = (S0 + maj) & MASK64;
      h = g; g = f; f = e; e = (d + temp1) & MASK64;
      d = c; c = b; b = a; a = (temp1 + temp2) & MASK64;
    }
    H[0] = (H[0] + a) & MASK64; H[1] = (H[1] + b) & MASK64;
    H[2] = (H[2] + c) & MASK64; H[3] = (H[3] + d) & MASK64;
    H[4] = (H[4] + e) & MASK64; H[5] = (H[5] + f) & MASK64;
    H[6] = (H[6] + g) & MASK64; H[7] = (H[7] + h) & MASK64;
  }
  const out = new Uint8Array(64);
  const odv = new DataView(out.buffer);
  for (let i = 0; i < 8; i++) odv.setBigUint64(i * 8, H[i], false);
  return out;
}

// ---------------- BLAKE2s (32-byte) ----------------
const B2S_IV = new Uint32Array([
  0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
  0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
]);
const B2S_SIGMA = [
  [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
  [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
  [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
  [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
  [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
  [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
  [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
  [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
  [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
  [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];

function b2sG(v, a, b, c, d, x, y) {
  v[a] = (v[a] + v[b] + x) >>> 0;
  v[d] = rotr32(v[d] ^ v[a], 16);
  v[c] = (v[c] + v[d]) >>> 0;
  v[b] = rotr32(v[b] ^ v[c], 12);
  v[a] = (v[a] + v[b] + y) >>> 0;
  v[d] = rotr32(v[d] ^ v[a], 8);
  v[c] = (v[c] + v[d]) >>> 0;
  v[b] = rotr32(v[b] ^ v[c], 7);
}

export function blake2s(input) {
  const h = new Uint32Array(B2S_IV);
  h[0] ^= 0x01010020; // outlen=32, keylen=0, fanout=1, depth=1
  const m = new Uint32Array(16);
  const v = new Uint32Array(16);

  const compress = (block, t, last) => {
    const dv = new DataView(block.buffer, block.byteOffset, 64);
    for (let i = 0; i < 16; i++) m[i] = dv.getUint32(i * 4, true);
    for (let i = 0; i < 8; i++) {
      v[i] = h[i];
      v[i + 8] = B2S_IV[i];
    }
    v[12] ^= t >>> 0;
    v[13] ^= Math.floor(t / 0x100000000) >>> 0;
    if (last) v[14] ^= 0xffffffff;
    for (let r = 0; r < 10; r++) {
      const s = B2S_SIGMA[r];
      b2sG(v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
      b2sG(v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
      b2sG(v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
      b2sG(v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
      b2sG(v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
      b2sG(v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
      b2sG(v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
      b2sG(v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
    }
    for (let i = 0; i < 8; i++) h[i] ^= v[i] ^ v[i + 8];
  };

  let offset = 0;
  while (input.length - offset > 64) {
    compress(input.subarray(offset, offset + 64), offset + 64, false);
    offset += 64;
  }
  const lastBlock = new Uint8Array(64);
  lastBlock.set(input.subarray(offset));
  compress(lastBlock, input.length, true);

  const out = new Uint8Array(32);
  const odv = new DataView(out.buffer);
  for (let i = 0; i < 8; i++) odv.setUint32(i * 4, h[i], true);
  return out;
}

function hmacBlake2s(key, data) {
  let k = key.length > 64 ? blake2s(key) : key;
  const ipad = new Uint8Array(64);
  const opad = new Uint8Array(64);
  ipad.fill(0x36);
  opad.fill(0x5c);
  for (let i = 0; i < k.length; i++) {
    ipad[i] ^= k[i];
    opad[i] ^= k[i];
  }
  const inner = blake2s(concatBytes(ipad, data));
  return blake2s(concatBytes(opad, inner));
}

function noiseHkdf(ck, ikm, count) {
  const tempKey = hmacBlake2s(ck, ikm);
  const out1 = hmacBlake2s(tempKey, new Uint8Array([1]));
  if (count === 1) return [out1];
  const out2 = hmacBlake2s(tempKey, concatBytes(out1, new Uint8Array([2])));
  if (count === 2) return [out1, out2];
  const out3 = hmacBlake2s(tempKey, concatBytes(out2, new Uint8Array([3])));
  return [out1, out2, out3];
}

// ---------------- ChaCha20-Poly1305 (RFC 8439) ----------------
const rotl32 = (x, n) => (x << n) | (x >>> (32 - n));

function chachaQR(s, a, b, c, d) {
  s[a] = (s[a] + s[b]) >>> 0; s[d] = rotl32(s[d] ^ s[a], 16);
  s[c] = (s[c] + s[d]) >>> 0; s[b] = rotl32(s[b] ^ s[c], 12);
  s[a] = (s[a] + s[b]) >>> 0; s[d] = rotl32(s[d] ^ s[a], 8);
  s[c] = (s[c] + s[d]) >>> 0; s[b] = rotl32(s[b] ^ s[c], 7);
}

function chacha20Block(key, counter, nonce) {
  const kdv = new DataView(key.buffer, key.byteOffset, 32);
  const ndv = new DataView(nonce.buffer, nonce.byteOffset, 12);
  const init = new Uint32Array([
    0x61707865, 0x3320646e, 0x79622d32, 0x6b206574,
    kdv.getUint32(0, true), kdv.getUint32(4, true), kdv.getUint32(8, true), kdv.getUint32(12, true),
    kdv.getUint32(16, true), kdv.getUint32(20, true), kdv.getUint32(24, true), kdv.getUint32(28, true),
    counter >>> 0,
    ndv.getUint32(0, true), ndv.getUint32(4, true), ndv.getUint32(8, true),
  ]);
  const s = new Uint32Array(init);
  for (let i = 0; i < 10; i++) {
    chachaQR(s, 0, 4, 8, 12); chachaQR(s, 1, 5, 9, 13);
    chachaQR(s, 2, 6, 10, 14); chachaQR(s, 3, 7, 11, 15);
    chachaQR(s, 0, 5, 10, 15); chachaQR(s, 1, 6, 11, 12);
    chachaQR(s, 2, 7, 8, 13); chachaQR(s, 3, 4, 9, 14);
  }
  const out = new Uint8Array(64);
  const odv = new DataView(out.buffer);
  for (let i = 0; i < 16; i++) odv.setUint32(i * 4, (s[i] + init[i]) >>> 0, true);
  return out;
}

function chacha20Xor(key, counter, nonce, data) {
  const out = new Uint8Array(data.length);
  for (let off = 0, blk = counter; off < data.length; off += 64, blk++) {
    const ks = chacha20Block(key, blk, nonce);
    const end = Math.min(64, data.length - off);
    for (let i = 0; i < end; i++) out[off + i] = data[off + i] ^ ks[i];
  }
  return out;
}

const P1305_P = (1n << 130n) - 5n;
function bytesToBigIntLE(b) {
  let res = 0n;
  for (let i = b.length - 1; i >= 0; i--) res = (res << 8n) | BigInt(b[i]);
  return res;
}
function bigIntToBytesLE(n, len) {
  const out = new Uint8Array(len);
  let x = n;
  for (let i = 0; i < len; i++) {
    out[i] = Number(x & 0xffn);
    x >>= 8n;
  }
  return out;
}

function poly1305Tag(otk, msg) {
  const rBytes = new Uint8Array(otk.subarray(0, 16));
  rBytes[3] &= 15; rBytes[7] &= 15; rBytes[11] &= 15; rBytes[15] &= 15;
  rBytes[4] &= 252; rBytes[8] &= 252; rBytes[12] &= 252;
  const r = bytesToBigIntLE(rBytes);
  const s = bytesToBigIntLE(otk.subarray(16, 32));
  let acc = 0n;
  for (let off = 0; off < msg.length; off += 16) {
    const chunk = msg.subarray(off, Math.min(off + 16, msg.length));
    const n = bytesToBigIntLE(chunk) + (1n << BigInt(chunk.length * 8));
    acc = ((acc + n) * r) % P1305_P;
  }
  return bigIntToBytesLE((acc + s) & ((1n << 128n) - 1n), 16);
}

function poly1305MacInput(aad, ct) {
  const aadPad = (16 - (aad.length % 16)) % 16;
  const ctPad = (16 - (ct.length % 16)) % 16;
  const lens = new Uint8Array(16);
  const dv = new DataView(lens.buffer);
  dv.setBigUint64(0, BigInt(aad.length), true);
  dv.setBigUint64(8, BigInt(ct.length), true);
  return concatBytes(aad, new Uint8Array(aadPad), ct, new Uint8Array(ctPad), lens);
}

export function aeadEncrypt(key, nonceVal, aad, pt) {
  const nonce = new Uint8Array(12);
  new DataView(nonce.buffer).setBigUint64(4, BigInt(nonceVal), true);
  const otk = chacha20Block(key, 0, nonce).subarray(0, 32);
  const ct = chacha20Xor(key, 1, nonce, pt);
  const tag = poly1305Tag(otk, poly1305MacInput(aad, ct));
  return concatBytes(ct, tag);
}

export function aeadDecrypt(key, nonceVal, aad, ctWithTag) {
  if (ctWithTag.length < 16) throw new Error('AEAD ciphertext too short');
  const ct = ctWithTag.subarray(0, ctWithTag.length - 16);
  const tag = ctWithTag.subarray(ctWithTag.length - 16);
  const nonce = new Uint8Array(12);
  new DataView(nonce.buffer).setBigUint64(4, BigInt(nonceVal), true);
  const otk = chacha20Block(key, 0, nonce).subarray(0, 32);
  const expected = poly1305Tag(otk, poly1305MacInput(aad, ct));
  let diff = 0;
  for (let i = 0; i < 16; i++) diff |= tag[i] ^ expected[i];
  if (diff !== 0) throw new Error('AEAD authentication failed');
  return chacha20Xor(key, 1, nonce, ct);
}

// ---------------- Curve25519 / X25519 ----------------
const P25519 = (1n << 255n) - 19n;
const modP = (x) => {
  const r = x % P25519;
  return r >= 0n ? r : r + P25519;
};
function powMod(base, exp, mod) {
  let res = 1n;
  let b = base % mod;
  let e = exp;
  while (e > 0n) {
    if (e & 1n) res = (res * b) % mod;
    b = (b * b) % mod;
    e >>= 1n;
  }
  return res;
}
const invP = (x) => powMod(modP(x), P25519 - 2n, P25519);

export function x25519(scalarBytes, uBytes) {
  const kBytes = new Uint8Array(scalarBytes);
  kBytes[0] &= 248;
  kBytes[31] &= 127;
  kBytes[31] |= 64;
  const k = bytesToBigIntLE(kBytes);

  const uCopy = new Uint8Array(uBytes);
  uCopy[31] &= 127;
  const u = modP(bytesToBigIntLE(uCopy));

  let x1 = u, x2 = 1n, z2 = 0n, x3 = u, z3 = 1n, swap = 0n;
  for (let t = 254; t >= 0; t--) {
    const kt = (k >> BigInt(t)) & 1n;
    swap ^= kt;
    if (swap) { [x2, x3] = [x3, x2]; [z2, z3] = [z3, z2]; }
    swap = kt;
    const A = modP(x2 + z2);
    const AA = modP(A * A);
    const B = modP(x2 - z2);
    const BB = modP(B * B);
    const E = modP(AA - BB);
    const C = modP(x3 + z3);
    const D = modP(x3 - z3);
    const DA = modP(D * A);
    const CB = modP(C * B);
    x3 = modP((DA + CB) * (DA + CB));
    z3 = modP(x1 * modP((DA - CB) * (DA - CB)));
    x2 = modP(AA * BB);
    z2 = modP(E * modP(AA + 121665n * E));
  }
  if (swap) { [x2, x3] = [x3, x2]; [z2, z3] = [z3, z2]; }
  return bigIntToBytesLE(modP(x2 * invP(z2)), 32);
}

const X25519_BASE = new Uint8Array(32);
X25519_BASE[0] = 9;
export const x25519PublicKey = (priv) => x25519(priv, X25519_BASE);

// ---------------- Ed25519 (RFC 8032) ----------------
const ED_L = (1n << 252n) + 27742317777372353535851937790883648493n;
const ED_D = modP(-121665n * invP(121666n));
const ED_SQRT_M1 = powMod(2n, (P25519 - 1n) / 4n, P25519);
const ED_BY = modP(4n * invP(5n));
const ED_BX = (() => {
  const y2 = modP(ED_BY * ED_BY);
  const u = modP(y2 - 1n);
  const v = modP(ED_D * y2 + 1n);
  let x = modP(u * powMod(v, 3n, P25519) * powMod(modP(u * powMod(v, 7n, P25519)), (P25519 - 5n) / 8n, P25519));
  if (modP(v * x * x) !== u) x = modP(x * ED_SQRT_M1);
  if (x & 1n) x = P25519 - x;
  return x;
})();
const ED_BASE = [ED_BX, ED_BY, 1n, modP(ED_BX * ED_BY)];

function edAdd(P, Q) {
  const [x1, y1, z1, t1] = P;
  const [x2, y2, z2, t2] = Q;
  const A = modP((y1 - x1) * (y2 - x2));
  const B = modP((y1 + x1) * (y2 + x2));
  const C = modP(t1 * 2n * ED_D * t2);
  const D = modP(z1 * 2n * z2);
  const E = modP(B - A);
  const F = modP(D - C);
  const G = modP(D + C);
  const H = modP(B + A);
  return [modP(E * F), modP(G * H), modP(F * G), modP(E * H)];
}

function edScalarMult(P, s) {
  let R = [0n, 1n, 1n, 0n];
  let Q = P;
  let k = s;
  while (k > 0n) {
    if (k & 1n) R = edAdd(R, Q);
    Q = edAdd(Q, Q);
    k >>= 1n;
  }
  return R;
}

function edEncodePoint(P) {
  const zi = invP(P[2]);
  const x = modP(P[0] * zi);
  const y = modP(P[1] * zi);
  const out = bigIntToBytesLE(y, 32);
  out[31] |= Number((x & 1n) << 7n);
  return out;
}

function edDecodePoint(bytes) {
  const yBytes = new Uint8Array(bytes);
  const sign = BigInt((yBytes[31] >> 7) & 1);
  yBytes[31] &= 0x7f;
  const y = bytesToBigIntLE(yBytes);
  if (y >= P25519) throw new Error('Invalid Ed25519 y');
  const y2 = modP(y * y);
  const u = modP(y2 - 1n);
  const v = modP(ED_D * y2 + 1n);
  let x = modP(u * powMod(v, 3n, P25519) * powMod(modP(u * powMod(v, 7n, P25519)), (P25519 - 5n) / 8n, P25519));
  if (modP(v * x * x) !== u) {
    x = modP(x * ED_SQRT_M1);
    if (modP(v * x * x) !== u) throw new Error('Invalid Ed25519 point');
  }
  if ((x & 1n) !== sign) x = P25519 - x;
  return [x, y, 1n, modP(x * y)];
}

export function ed25519PublicKey(seed32) {
  const h = sha512(seed32);
  const aBytes = new Uint8Array(h.subarray(0, 32));
  aBytes[0] &= 248; aBytes[31] &= 127; aBytes[31] |= 64;
  const a = bytesToBigIntLE(aBytes);
  return edEncodePoint(edScalarMult(ED_BASE, a));
}

export function ed25519Sign(seed32, msg) {
  const h = sha512(seed32);
  const aBytes = new Uint8Array(h.subarray(0, 32));
  aBytes[0] &= 248; aBytes[31] &= 127; aBytes[31] |= 64;
  const a = bytesToBigIntLE(aBytes);
  const pk = edEncodePoint(edScalarMult(ED_BASE, a));
  const r = bytesToBigIntLE(sha512(concatBytes(h.subarray(32, 64), msg))) % ED_L;
  const R = edEncodePoint(edScalarMult(ED_BASE, r));
  const k = bytesToBigIntLE(sha512(concatBytes(R, pk, msg))) % ED_L;
  const S = (r + k * a) % ED_L;
  return concatBytes(R, bigIntToBytesLE(S, 32));
}

export function ed25519Verify(pkBytes, msg, sigBytes) {
  if (sigBytes.length !== 64) return false;
  try {
    const A = edDecodePoint(pkBytes);
    const RBytes = sigBytes.subarray(0, 32);
    const R = edDecodePoint(RBytes);
    const S = bytesToBigIntLE(sigBytes.subarray(32, 64));
    if (S >= ED_L) return false;
    const k = bytesToBigIntLE(sha512(concatBytes(RBytes, pkBytes, msg))) % ED_L;
    const lhs = edScalarMult(ED_BASE, S);
    const rhs = edAdd(R, edScalarMult(A, k));
    const lEnc = edEncodePoint(lhs);
    const rEnc = edEncodePoint(rhs);
    for (let i = 0; i < 32; i++) if (lEnc[i] !== rEnc[i]) return false;
    return true;
  } catch {
    return false;
  }
}

// ---------------- DeskControl Identity Helpers ----------------
export function derivePeerId(ed25519Pk, idSalt) {
  const saltBytes = new Uint8Array(4);
  new DataView(saltBytes.buffer).setUint32(0, idSalt, true);
  const digest = sha256(concatBytes(te.encode('rdesk-peer-id-v1'), ed25519Pk, saltBytes));
  const val = new DataView(digest.buffer).getUint32(0, true);
  return 100_000_000 + (val % 900_000_000);
}

export function peerFingerprint(ed25519Pk) {
  const d = sha256(concatBytes(te.encode('rdesk-fp-v1'), ed25519Pk));
  const hex = (b) => b.toString(16).toUpperCase().padStart(2, '0');
  return `${hex(d[0])}${hex(d[1])}-${hex(d[2])}${hex(d[3])}-${hex(d[4])}${hex(d[5])}-${hex(d[6])}${hex(d[7])}`;
}

export function sessionSasCode(handshakeHash) {
  const d = sha256(concatBytes(te.encode('rdesk-sas-v1'), handshakeHash));
  const num = new DataView(d.buffer).getUint32(0, false) % 1_000_000;
  return `${String(Math.floor(num / 1000)).padStart(3, '0')}-${String(num % 1000).padStart(3, '0')}`;
}

export function generateIdentity() {
  const edSeed = randomBytes(32);
  const xPriv = randomBytes(32);
  const saltBytes = randomBytes(4);
  const idSalt = new DataView(saltBytes.buffer).getUint32(0, true);
  return identityFromParts(edSeed, xPriv, idSalt);
}

export function identityFromParts(edSeed, xPrivIn, idSalt) {
  const edPub = ed25519PublicKey(edSeed);
  const xPriv = new Uint8Array(xPrivIn);
  xPriv[0] &= 248; xPriv[31] &= 127; xPriv[31] |= 64;
  const xPub = x25519PublicKey(xPriv);
  const peerId = derivePeerId(edPub, idSalt);
  return { edSeed, edPub, xPriv, xPub, idSalt, peerId };
}

export function signRegistration(id, nonce32) {
  const pidBytes = new Uint8Array(4);
  new DataView(pidBytes.buffer).setUint32(0, id.peerId, true);
  const msg = concatBytes(te.encode('rdesk-register-v1'), nonce32, pidBytes, id.xPub);
  return ed25519Sign(id.edSeed, msg);
}

export function buildIdentityProof(id) {
  const pidBytes = new Uint8Array(4);
  const saltBytes = new Uint8Array(4);
  new DataView(pidBytes.buffer).setUint32(0, id.peerId, true);
  new DataView(saltBytes.buffer).setUint32(0, id.idSalt, true);
  const msg = concatBytes(te.encode('rdesk-identity-v1'), id.xPub, pidBytes, saltBytes);
  return {
    peerId: id.peerId,
    idSalt: id.idSalt,
    ed25519Pk: id.edPub,
    signature: ed25519Sign(id.edSeed, msg),
  };
}

export function verifyIdentityProof(proof, remoteX25519Pk, expectedPeerId) {
  const derived = derivePeerId(proof.ed25519Pk, proof.idSalt);
  if (derived !== proof.peerId) throw new Error(`PeerId mismatch: ${proof.peerId} != ${derived}`);
  if (expectedPeerId != null && proof.peerId !== expectedPeerId) {
    throw new Error(`Unexpected PeerId: got ${proof.peerId}, expected ${expectedPeerId}`);
  }
  const pidBytes = new Uint8Array(4);
  const saltBytes = new Uint8Array(4);
  new DataView(pidBytes.buffer).setUint32(0, proof.peerId, true);
  new DataView(saltBytes.buffer).setUint32(0, proof.idSalt, true);
  const msg = concatBytes(te.encode('rdesk-identity-v1'), remoteX25519Pk, pidBytes, saltBytes);
  if (!ed25519Verify(proof.ed25519Pk, msg, proof.signature)) {
    throw new Error('Identity signature verification failed');
  }
}

// ---------------- Noise_XX_25519_ChaChaPoly_BLAKE2s ----------------
class CipherState {
  constructor(k = null) {
    this.k = k;
    this.n = 0;
  }
  hasKey() { return this.k !== null; }
  encryptWithAd(ad, pt) {
    if (!this.k) return pt;
    return aeadEncrypt(this.k, this.n++, ad, pt);
  }
  decryptWithAd(ad, ct) {
    if (!this.k) return ct;
    return aeadDecrypt(this.k, this.n++, ad, ct);
  }
}

export class NoiseXXInitiator {
  constructor(identity) {
    this.id = identity;
    const protoBytes = te.encode('Noise_XX_25519_ChaChaPoly_BLAKE2s');
    this.h = protoBytes.length <= 32
      ? concatBytes(protoBytes, new Uint8Array(32 - protoBytes.length))
      : blake2s(protoBytes);
    this.ck = new Uint8Array(this.h);
    this.cs = new CipherState(null);
    // Empty prologue (snow default)
    this.h = blake2s(this.h);
    this.ePriv = randomBytes(32);
    this.ePriv[0] &= 248; this.ePriv[31] &= 127; this.ePriv[31] |= 64;
    this.ePub = x25519PublicKey(this.ePriv);
    this.rePub = null;
    this.rsPub = null;
  }

  _mixHash(data) {
    this.h = blake2s(concatBytes(this.h, data));
  }

  _mixKey(ikm) {
    const [newCk, tempK] = noiseHkdf(this.ck, ikm, 2);
    this.ck = newCk;
    this.cs = new CipherState(tempK);
  }

  _encryptAndHash(pt) {
    const ct = this.cs.encryptWithAd(this.h, pt);
    this._mixHash(ct);
    return ct;
  }

  _decryptAndHash(ct) {
    const pt = this.cs.decryptWithAd(this.h, ct);
    this._mixHash(ct);
    return pt;
  }

  // Message 1: -> e
  writeMsg1() {
    this._mixHash(this.ePub);
    const tail = this._encryptAndHash(new Uint8Array(0));
    return concatBytes(this.ePub, tail);
  }

  // Message 2: <- e, ee, s, es
  // Message 3: -> s, se
  processMsg2AndWriteMsg3(msg2, decodeVersioned, encodeVersioned, expectedPeerId) {
    if (msg2.length < 32 + 48 + 16) throw new Error('Noise msg2 too short');
    this.rePub = msg2.subarray(0, 32);
    this._mixHash(this.rePub);
    this._mixKey(x25519(this.ePriv, this.rePub));

    const encS = msg2.subarray(32, 32 + 48);
    this.rsPub = this._decryptAndHash(encS);
    this._mixKey(x25519(this.ePriv, this.rsPub));

    const payload2 = this._decryptAndHash(msg2.subarray(80));
    const proof = decodeVersioned('IdentityProof', payload2);
    verifyIdentityProof(proof, this.rsPub, expectedPeerId);

    // Write msg 3: -> s, se
    const encMyS = this._encryptAndHash(this.id.xPub);
    this._mixKey(x25519(this.id.xPriv, this.rePub));
    const myProofBytes = encodeVersioned('IdentityProof', buildIdentityProof(this.id));
    const encPayload3 = this._encryptAndHash(myProofBytes);
    const msg3 = concatBytes(encMyS, encPayload3);

    const [k1, k2] = noiseHkdf(this.ck, new Uint8Array(0), 2);
    const channel = new NoiseChannel(new CipherState(k1), new CipherState(k2));
    const peer = {
      peerId: proof.peerId,
      ed25519Pk: proof.ed25519Pk,
      fingerprint: peerFingerprint(proof.ed25519Pk),
      sessionSas: sessionSasCode(this.h),
    };
    return { msg3, channel, peer };
  }
}

export class NoiseChannel {
  constructor(sendCs, recvCs) {
    this.sendCs = sendCs;
    this.recvCs = recvCs;
    this.reassembly = [];
    this.inMessage = false;
  }

  encryptFrame(plaintext) {
    const MAX_CHUNK = 60_000;
    const packets = [];
    if (plaintext.length === 0) {
      packets.push(this.sendCs.encryptWithAd(new Uint8Array(0), new Uint8Array([0x03])));
      return packets;
    }
    const total = Math.ceil(plaintext.length / MAX_CHUNK);
    for (let i = 0; i < total; i++) {
      const slice = plaintext.subarray(i * MAX_CHUNK, (i + 1) * MAX_CHUNK);
      let flags = 0;
      if (i === 0) flags |= 0x01;
      if (i + 1 === total) flags |= 0x02;
      const chunk = new Uint8Array(1 + slice.length);
      chunk[0] = flags;
      chunk.set(slice, 1);
      packets.push(this.sendCs.encryptWithAd(new Uint8Array(0), chunk));
    }
    return packets;
  }

  decryptPacket(packet) {
    const pt = this.recvCs.decryptWithAd(new Uint8Array(0), packet);
    if (pt.length === 0) throw new Error('Empty noise chunk');
    const flags = pt[0];
    const body = pt.subarray(1);
    if (flags & 0x01) {
      this.reassembly = [];
      this.inMessage = true;
    } else if (!this.inMessage) {
      throw new Error('Unexpected continuation chunk');
    }
    this.reassembly.push(body);
    if (flags & 0x02) {
      this.inMessage = false;
      const full = concatBytes(...this.reassembly);
      this.reassembly = [];
      return full;
    }
    return null;
  }
}
