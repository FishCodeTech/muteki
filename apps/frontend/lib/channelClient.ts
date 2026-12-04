import { resolveAppUrl } from "./appOrigin";
import { apiRequestUrl } from "./serviceAuth";

export const MTP1_MAGIC = [0x4d, 0x54, 0x4b, 0x31] as const;
export const MTP1_VERSION = 1;
export const FLAG_ZSTD = 0x0001;
export const FLAG_HDR_DICT = 0x0002;
export const MAX_FRAME_PAYLOAD = 0xffffff;

export const FRAME_TYPE = {
  HELLO: 0x01,
  PING: 0x02,
  PONG: 0x03,
  GOAWAY: 0x04,
  WINDOW_UPDATE: 0x05,
  OPEN_REQ: 0x10,
  OPEN_RES: 0x11,
  DATA: 0x12,
  RESET: 0x13,
  AUTH_UPDATE: 0x14,
} as const;

export const FRAME_FLAG = {
  FIN: 0x01,
  ZSTD: 0x02,
  BINARY: 0x04,
  ERROR: 0x08,
} as const;

export const OP_KIND = {
  RPC: 0,
  EVENT_STREAM: 1,
  DUPLEX_STREAM: 2,
} as const;

export type OpKind = (typeof OP_KIND)[keyof typeof OP_KIND];

const METHODS = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] as const;

export const PATH_PREFIX_TOKENS: ReadonlyArray<readonly [number, string]> = [
  [0x01, "/api/threads/"],
  [0x02, "/api/runs/"],
  [0x03, "/api/settings/"],
  [0x04, "/api/src/"],
  [0x05, "/api/competitions/"],
  [0x06, "/api/auth/"],
  [0x07, "/api/workspaces/"],
  [0x08, "/api/operations/"],
  [0x09, "/api/"],
];

export const STATIC_HEADER_NAMES = [
  "accept",
  "accept-encoding",
  "accept-language",
  "authorization",
  "cache-control",
  "connection",
  "content-disposition",
  "content-encoding",
  "content-length",
  "content-type",
  "cookie",
  "date",
  "etag",
  "expect",
  "expires",
  "host",
  "if-match",
  "if-modified-since",
  "if-none-match",
  "keep-alive",
  "last-modified",
  "location",
  "origin",
  "pragma",
  "range",
  "referer",
  "retry-after",
  "sec-websocket-accept",
  "sec-websocket-key",
  "sec-websocket-protocol",
  "sec-websocket-version",
  "server",
  "set-cookie",
  "te",
  "transfer-encoding",
  "upgrade",
  "user-agent",
  "vary",
  "www-authenticate",
  "x-content-type-options",
  "x-desktop-control",
  "x-forwarded-for",
  "x-forwarded-host",
  "x-forwarded-proto",
  "x-muteki-desktop-proxy",
  "x-muteki-service-id",
  "x-request-id",
  "last-event-id",
] as const;

export const STATIC_HEADER_VALUES = [
  "application/json",
  "application/json; charset=utf-8",
  "text/plain; charset=utf-8",
  "text/html; charset=utf-8",
  "text/event-stream",
  "text/css; charset=utf-8",
  "application/javascript; charset=utf-8",
  "application/octet-stream",
  "application/x-ndjson",
  "image/svg+xml",
  "image/png",
  "image/webp",
  "no-cache",
  "no-store",
  "no-cache, no-transform",
  "nosniff",
  "*/*",
  "application/json, text/plain, */*",
  "gzip, deflate, br",
  "keep-alive",
  "close",
  "Origin",
  "1",
  "0",
  "true",
  "false",
  "text/plain",
  "text/html",
  "application/pdf",
  "multipart/form-data",
  "application/x-www-form-urlencoded",
  "muteki-app://workbench",
] as const;

const HEADER_NAME_INDEX = new Map<string, number>(STATIC_HEADER_NAMES.map((n, i) => [n, i + 1]));
const HEADER_VALUE_INDEX = new Map<string, number>(STATIC_HEADER_VALUES.map((v, i) => [v, i + 1]));
const PATH_TOKEN_MAP = new Map<number, string>(PATH_PREFIX_TOKENS);

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder("utf-8", { fatal: true });

export interface MtpFrame {
  frameType: number;
  flags: number;
  streamId: number;
  payload: Uint8Array;
}

export interface HelloPayload {
  flags: number;
  maxFrameSize: number;
  initStreamWin: number;
  initConnWin: number;
  authToken: string | null;
  desktopControlToken: string | null;
  peerLabel: string;
}

export type HeaderTuple = [string, string];

export interface OpenReqPayload {
  opKind: OpKind;
  method: string;
  pathAndQuery: string;
  headers: HeaderTuple[];
  body: Uint8Array;
}

export interface OpenResPayload {
  status: number;
  headers: HeaderTuple[];
  body: Uint8Array;
}

export interface ChannelStats {
  transport: string;
  txRawBytes: number;
  txWireBytes: number;
  rxRawBytes: number;
  rxWireBytes: number;
  activeStreams: number;
  lastRttMs: number | null;
}

class ByteWriter {
  private chunks: number[] = [];

  u8(v: number): void {
    this.chunks.push(v & 0xff);
  }

  u16(v: number): void {
    this.chunks.push((v >>> 8) & 0xff, v & 0xff);
  }

  u24(v: number): void {
    this.chunks.push((v >>> 16) & 0xff, (v >>> 8) & 0xff, v & 0xff);
  }

  u32(v: number): void {
    this.chunks.push((v >>> 24) & 0xff, (v >>> 16) & 0xff, (v >>> 8) & 0xff, v & 0xff);
  }

  varint(v: number): void {
    let val = v >>> 0;
    while (val >= 0x80) {
      this.chunks.push((val & 0x7f) | 0x80);
      val >>>= 7;
    }
    this.chunks.push(val & 0x7f);
  }

  bytes(data: Uint8Array): void {
    for (let i = 0; i < data.length; i += 1) {
      this.chunks.push(data[i]);
    }
  }

  str(s: string): void {
    const encoded = textEncoder.encode(s);
    this.varint(encoded.length);
    this.bytes(encoded);
  }

  optStr(s: string | null | undefined): void {
    if (s === null || s === undefined) {
      this.u8(0x00);
    } else {
      this.u8(0x01);
      this.str(s);
    }
  }

  toUint8Array(): Uint8Array {
    return new Uint8Array(this.chunks);
  }
}

class ByteReader {
  private view: DataView;

  constructor(private readonly buf: Uint8Array, public offset = 0) {
    this.view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  }

  remaining(): number {
    return this.buf.length - this.offset;
  }

  private ensure(n: number): void {
    if (this.offset + n > this.buf.length) {
      throw new Error("MTP1 unexpected end of buffer");
    }
  }

  u8(): number {
    this.ensure(1);
    const v = this.buf[this.offset];
    this.offset += 1;
    return v;
  }

  u16(): number {
    this.ensure(2);
    const v = this.view.getUint16(this.offset, false);
    this.offset += 2;
    return v;
  }

  u32(): number {
    this.ensure(4);
    const v = this.view.getUint32(this.offset, false);
    this.offset += 4;
    return v;
  }

  varint(): number {
    const { value, nextOffset } = decodeVarint(this.buf, this.offset);
    this.offset = nextOffset;
    return value;
  }

  bytes(len: number): Uint8Array {
    this.ensure(len);
    const slice = this.buf.slice(this.offset, this.offset + len);
    this.offset += len;
    return slice;
  }

  str(): string {
    const len = this.varint();
    this.ensure(len);
    const slice = this.buf.subarray(this.offset, this.offset + len);
    this.offset += len;
    return textDecoder.decode(slice);
  }

  optStr(): string | null {
    const present = this.u8();
    if (present === 0x00) return null;
    if (present === 0x01) return this.str();
    throw new Error(`MTP1 invalid OptStr tag: ${present}`);
  }

  rest(): Uint8Array {
    const slice = this.buf.slice(this.offset);
    this.offset = this.buf.length;
    return slice;
  }
}

export function encodeVarint(value: number): Uint8Array {
  const w = new ByteWriter();
  w.varint(value);
  return w.toUint8Array();
}

export function decodeVarint(buf: Uint8Array, offset = 0): { value: number; nextOffset: number } {
  let result = 0;
  let shift = 0;
  let pos = offset;
  while (true) {
    if (pos >= buf.length) throw new Error("MTP1 varint truncated");
    const b = buf[pos];
    pos += 1;
    if (shift >= 28 && b > 0x0f) throw new Error("MTP1 varint overflow");
    result = (result | ((b & 0x7f) << shift)) >>> 0;
    if ((b & 0x80) === 0) {
      return { value: result, nextOffset: pos };
    }
    shift += 7;
  }
}

export function encodePreface(caps = FLAG_HDR_DICT): Uint8Array {
  const out = new Uint8Array(8);
  out[0] = MTP1_MAGIC[0];
  out[1] = MTP1_MAGIC[1];
  out[2] = MTP1_MAGIC[2];
  out[3] = MTP1_MAGIC[3];
  const view = new DataView(out.buffer);
  view.setUint16(4, MTP1_VERSION, false);
  view.setUint16(6, caps & 0xffff, false);
  return out;
}

export function decodePreface(buf: Uint8Array): { version: number; caps: number } {
  if (buf.length < 8) throw new Error("MTP1 preface too short");
  for (let i = 0; i < 4; i += 1) {
    if (buf[i] !== MTP1_MAGIC[i]) throw new Error("MTP1 invalid preface magic");
  }
  const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  const version = view.getUint16(4, false);
  if (version !== MTP1_VERSION) throw new Error(`MTP1 unsupported version: ${version}`);
  return { version, caps: view.getUint16(6, false) };
}

export function encodeFrame(frame: MtpFrame): Uint8Array {
  if (frame.payload.length > MAX_FRAME_PAYLOAD) {
    throw new Error(`MTP1 payload exceeds max length: ${frame.payload.length}`);
  }
  const out = new Uint8Array(9 + frame.payload.length);
  out[0] = frame.frameType & 0xff;
  out[1] = frame.flags & 0xff;
  const view = new DataView(out.buffer);
  view.setUint32(2, frame.streamId >>> 0, false);
  const len = frame.payload.length;
  out[6] = (len >>> 16) & 0xff;
  out[7] = (len >>> 8) & 0xff;
  out[8] = len & 0xff;
  out.set(frame.payload, 9);
  return out;
}

export function decodeFrame(buf: Uint8Array, offset = 0): { frame: MtpFrame; nextOffset: number } | null {
  if (buf.length - offset < 9) return null;
  const view = new DataView(buf.buffer, buf.byteOffset + offset, buf.length - offset);
  const frameType = buf[offset];
  const flags = buf[offset + 1];
  const streamId = view.getUint32(2, false);
  const payloadLen = (buf[offset + 6] << 16) | (buf[offset + 7] << 8) | buf[offset + 8];
  if (buf.length - offset < 9 + payloadLen) return null;
  const payload = buf.slice(offset + 9, offset + 9 + payloadLen);
  return {
    frame: { frameType, flags, streamId, payload },
    nextOffset: offset + 9 + payloadLen,
  };
}

function writeHeaders(w: ByteWriter, headers: HeaderTuple[]): void {
  w.varint(headers.length);
  for (const [rawName, rawVal] of headers) {
    const lowerName = rawName.toLowerCase();
    const nameTag = HEADER_NAME_INDEX.get(lowerName) ?? 0;
    w.u8(nameTag);
    if (nameTag === 0) w.str(lowerName);
    const valTag = HEADER_VALUE_INDEX.get(rawVal) ?? 0;
    w.u8(valTag);
    if (valTag === 0) w.str(rawVal);
  }
}

function readHeaders(r: ByteReader): HeaderTuple[] {
  const count = r.varint();
  const headers: HeaderTuple[] = [];
  for (let i = 0; i < count; i += 1) {
    const nameTag = r.u8();
    const name = nameTag === 0
      ? r.str()
      : STATIC_HEADER_NAMES[nameTag - 1] ?? (() => { throw new Error(`MTP1 invalid header name tag: ${nameTag}`); })();
    const valTag = r.u8();
    const value = valTag === 0
      ? r.str()
      : STATIC_HEADER_VALUES[valTag - 1] ?? (() => { throw new Error(`MTP1 invalid header value tag: ${valTag}`); })();
    headers.push([name, value]);
  }
  return headers;
}

export function encodeHello(payload: HelloPayload): Uint8Array {
  const w = new ByteWriter();
  w.u16(payload.flags);
  w.u32(payload.maxFrameSize);
  w.u32(payload.initStreamWin);
  w.u32(payload.initConnWin);
  w.optStr(payload.authToken);
  w.optStr(payload.desktopControlToken);
  w.str(payload.peerLabel);
  return w.toUint8Array();
}

export function decodeHello(payload: Uint8Array): HelloPayload {
  const r = new ByteReader(payload);
  return {
    flags: r.u16(),
    maxFrameSize: r.u32(),
    initStreamWin: r.u32(),
    initConnWin: r.u32(),
    authToken: r.optStr(),
    desktopControlToken: r.optStr(),
    peerLabel: r.str(),
  };
}

export function encodeGoAway(lastStreamId: number, code: number, reason: string): Uint8Array {
  const w = new ByteWriter();
  w.u32(lastStreamId);
  w.u16(code);
  w.str(reason);
  return w.toUint8Array();
}

export function decodeGoAway(payload: Uint8Array): { lastStreamId: number; code: number; reason: string } {
  const r = new ByteReader(payload);
  return { lastStreamId: r.u32(), code: r.u16(), reason: r.str() };
}

export function encodeWindowUpdate(delta: number): Uint8Array {
  const w = new ByteWriter();
  w.u32(delta);
  return w.toUint8Array();
}

export function decodeWindowUpdate(payload: Uint8Array): number {
  const r = new ByteReader(payload);
  return r.u32();
}

export function encodeReset(code: number, message: string): Uint8Array {
  const w = new ByteWriter();
  w.u16(code);
  w.str(message);
  return w.toUint8Array();
}

export function decodeReset(payload: Uint8Array): { code: number; message: string } {
  const r = new ByteReader(payload);
  return { code: r.u16(), message: r.str() };
}

export function encodeAuthUpdate(token: string | null): Uint8Array {
  const w = new ByteWriter();
  w.optStr(token);
  return w.toUint8Array();
}

export function decodeAuthUpdate(payload: Uint8Array): string | null {
  const r = new ByteReader(payload);
  return r.optStr();
}

export function encodeOpenReq(req: OpenReqPayload): Uint8Array {
  const w = new ByteWriter();
  w.u8(req.opKind);
  const upperMethod = req.method.toUpperCase();
  const methodIdx = METHODS.indexOf(upperMethod as (typeof METHODS)[number]);
  if (methodIdx >= 0) {
    w.u8(methodIdx);
  } else {
    w.u8(255);
    w.str(upperMethod);
  }
  let matchedTok = 0x00;
  let suffix = req.pathAndQuery;
  for (const [tok, prefix] of PATH_PREFIX_TOKENS) {
    if (req.pathAndQuery.startsWith(prefix)) {
      matchedTok = tok;
      suffix = req.pathAndQuery.slice(prefix.length);
      break;
    }
  }
  w.u8(matchedTok);
  w.str(suffix);
  writeHeaders(w, req.headers);
  w.bytes(req.body);
  return w.toUint8Array();
}

export function decodeOpenReq(payload: Uint8Array): OpenReqPayload {
  const r = new ByteReader(payload);
  const rawOp = r.u8();
  if (rawOp !== 0 && rawOp !== 1 && rawOp !== 2) {
    throw new Error(`MTP1 invalid opKind: ${rawOp}`);
  }
  const methodTag = r.u8();
  const method = methodTag === 255
    ? r.str()
    : METHODS[methodTag] ?? (() => { throw new Error(`MTP1 invalid method tag: ${methodTag}`); })();
  const prefixTok = r.u8();
  const suffix = r.str();
  let pathAndQuery: string;
  if (prefixTok === 0x00) {
    pathAndQuery = suffix;
  } else {
    const prefix = PATH_TOKEN_MAP.get(prefixTok);
    if (!prefix) throw new Error(`MTP1 invalid path token: ${prefixTok}`);
    pathAndQuery = `${prefix}${suffix}`;
  }
  const headers = readHeaders(r);
  const body = r.rest();
  return { opKind: rawOp, method, pathAndQuery, headers, body };
}

export function encodeOpenRes(res: OpenResPayload): Uint8Array {
  const w = new ByteWriter();
  w.u16(res.status);
  writeHeaders(w, res.headers);
  w.bytes(res.body);
  return w.toUint8Array();
}

export function decodeOpenRes(payload: Uint8Array): OpenResPayload {
  const r = new ByteReader(payload);
  const status = r.u16();
  const headers = readHeaders(r);
  const body = r.rest();
  return { status, headers, body };
}

function concatBytes(a: Uint8Array, b: Uint8Array): Uint8Array {
  if (a.length === 0) return b;
  if (b.length === 0) return a;
  const out = new Uint8Array(a.length + b.length);
  out.set(a, 0);
  out.set(b, a.length);
  return out;
}

function normalizeHeaders(input?: HeaderTuple[] | Record<string, string>): HeaderTuple[] {
  if (!input) return [];
  if (Array.isArray(input)) return input;
  return Object.entries(input);
}

function resolveChannelWsUrl(path = "/api/channel"): string {
  const httpTarget = resolveAppUrl(apiRequestUrl(path));
  httpTarget.protocol = httpTarget.protocol === "https:" ? "wss:" : "ws:";
  return httpTarget.toString();
}

interface PendingStream {
  status: number;
  headers: HeaderTuple[];
  hasResponse: boolean;
  chunks: Uint8Array[];
  resolve: (value: { status: number; headers: HeaderTuple[]; body: Uint8Array }) => void;
  reject: (reason: Error) => void;
}

export class ChannelWsClient {
  private ws: WebSocket | null = null;
  private closed = false;
  private nextStreamId = 1;
  private rxBuf: Uint8Array = new Uint8Array(0);
  private serverPrefaceRead = false;
  private connectPromise: Promise<void> | null = null;
  private streams = new Map<number, PendingStream>();
  private pendingPings = new Map<string, { sentAt: number; resolve: (rtt: number) => void; reject: (err: Error) => void }>();
  private txRawBytes = 0;
  private txWireBytes = 0;
  private rxRawBytes = 0;
  private rxWireBytes = 0;
  private lastRttMs: number | null = null;
  private readonly url: string;

  constructor(url?: string) {
    this.url = url ?? resolveChannelWsUrl();
  }

  isClosed(): boolean {
    return this.closed;
  }

  stats(): ChannelStats {
    return {
      transport: this.url.startsWith("wss:") ? "wss" : "ws",
      txRawBytes: this.txRawBytes,
      txWireBytes: this.txWireBytes,
      rxRawBytes: this.rxRawBytes,
      rxWireBytes: this.rxWireBytes,
      activeStreams: this.streams.size,
      lastRttMs: this.lastRttMs,
    };
  }

  connect(): Promise<void> {
    if (this.closed) return Promise.reject(new Error("ChannelWsClient is closed"));
    if (this.ws && this.ws.readyState === WebSocket.OPEN && this.serverPrefaceRead) {
      return Promise.resolve();
    }
    if (this.connectPromise) return this.connectPromise;

    this.connectPromise = new Promise<void>((resolve, reject) => {
      const ws = new WebSocket(this.url);
      ws.binaryType = "arraybuffer";
      this.ws = ws;
      let settled = false;

      const failConnect = (err: Error) => {
        if (!settled) {
          settled = true;
          this.connectPromise = null;
          reject(err);
        }
        this.failAll(err);
      };

      ws.onopen = () => {
        const preface = encodePreface(FLAG_HDR_DICT);
        const hello = encodeFrame({
          frameType: FRAME_TYPE.HELLO,
          flags: 0,
          streamId: 0,
          payload: encodeHello({
            flags: FLAG_HDR_DICT,
            maxFrameSize: 16 * 1024 * 1024,
            initStreamWin: 2 * 1024 * 1024,
            initConnWin: 8 * 1024 * 1024,
            authToken: null,
            desktopControlToken: null,
            peerLabel: "muteki-web",
          }),
        });
        this.txWireBytes += preface.length + hello.length;
        ws.send(preface);
        ws.send(hello);
      };

      ws.onmessage = (event) => {
        if (!(event.data instanceof ArrayBuffer)) return;
        const incoming = new Uint8Array(event.data);
        this.rxWireBytes += incoming.length;
        this.rxBuf = concatBytes(this.rxBuf, incoming);

        try {
          if (!this.serverPrefaceRead) {
            if (this.rxBuf.length < 8) return;
            decodePreface(this.rxBuf.subarray(0, 8));
            this.rxBuf = this.rxBuf.slice(8);
            this.serverPrefaceRead = true;
          }

          while (true) {
            const decoded = decodeFrame(this.rxBuf, 0);
            if (!decoded) break;
            this.rxBuf = this.rxBuf.slice(decoded.nextOffset);
            const { frame } = decoded;
            if (frame.frameType === FRAME_TYPE.HELLO && !settled) {
              settled = true;
              this.connectPromise = null;
              resolve();
              continue;
            }
            this.handleFrame(frame);
          }
        } catch (err) {
          failConnect(err instanceof Error ? err : new Error(String(err)));
        }
      };

      ws.onerror = () => {
        failConnect(new Error("MTP1 WebSocket transport error"));
      };

      ws.onclose = () => {
        this.closed = true;
        failConnect(new Error("MTP1 WebSocket closed"));
      };
    });

    return this.connectPromise;
  }

  private handleFrame(frame: MtpFrame): void {
    if (frame.frameType === FRAME_TYPE.PING) {
      this.sendFrame({
        frameType: FRAME_TYPE.PONG,
        flags: 0,
        streamId: 0,
        payload: frame.payload.slice(0, 8),
      });
      return;
    }

    if (frame.frameType === FRAME_TYPE.PONG) {
      const key = Array.from(frame.payload.slice(0, 8)).join(",");
      const pending = this.pendingPings.get(key);
      if (pending) {
        this.pendingPings.delete(key);
        const rtt = Math.max(0, Math.round(performance.now() - pending.sentAt));
        this.lastRttMs = rtt;
        pending.resolve(rtt);
      }
      return;
    }

    if (frame.frameType === FRAME_TYPE.GOAWAY) {
      const goAway = decodeGoAway(frame.payload);
      this.failAll(new Error(`MTP1 GoAway (${goAway.code}): ${goAway.reason}`));
      return;
    }

    const stream = this.streams.get(frame.streamId);
    if (!stream) return;

    if (frame.frameType === FRAME_TYPE.OPEN_RES) {
      const res = decodeOpenRes(frame.payload);
      stream.status = res.status;
      stream.headers = res.headers;
      stream.hasResponse = true;
      if (res.body.length > 0) {
        this.rxRawBytes += res.body.length;
        stream.chunks.push(res.body);
      }
      if ((frame.flags & FRAME_FLAG.FIN) !== 0) {
        this.finishStream(frame.streamId, stream);
      }
      return;
    }

    if (frame.frameType === FRAME_TYPE.DATA) {
      if (frame.payload.length > 0) {
        this.rxRawBytes += frame.payload.length;
        stream.chunks.push(frame.payload);
      }
      if ((frame.flags & FRAME_FLAG.FIN) !== 0) {
        this.finishStream(frame.streamId, stream);
      }
      return;
    }

    if (frame.frameType === FRAME_TYPE.RESET) {
      const reset = decodeReset(frame.payload);
      this.streams.delete(frame.streamId);
      stream.reject(new Error(`MTP1 stream reset (${reset.code}): ${reset.message}`));
    }
  }

  private finishStream(streamId: number, stream: PendingStream): void {
    this.streams.delete(streamId);
    const total = stream.chunks.reduce((acc, c) => acc + c.length, 0);
    const body = new Uint8Array(total);
    let offset = 0;
    for (const chunk of stream.chunks) {
      body.set(chunk, offset);
      offset += chunk.length;
    }
    stream.resolve({ status: stream.status, headers: stream.headers, body });
  }

  private sendFrame(frame: MtpFrame): void {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
      throw new Error("MTP1 WebSocket is not open");
    }
    const wire = encodeFrame(frame);
    this.txWireBytes += wire.length;
    this.ws.send(wire);
  }

  private failAll(err: Error): void {
    for (const [id, stream] of this.streams) {
      this.streams.delete(id);
      stream.reject(err);
    }
    for (const [key, ping] of this.pendingPings) {
      this.pendingPings.delete(key);
      ping.reject(err);
    }
  }

  async ping(): Promise<number> {
    await this.connect();
    const nonce = new Uint8Array(8);
    if (typeof crypto !== "undefined" && typeof crypto.getRandomValues === "function") {
      crypto.getRandomValues(nonce);
    } else {
      for (let i = 0; i < 8; i += 1) nonce[i] = Math.floor(Math.random() * 256);
    }
    const key = Array.from(nonce).join(",");
    return new Promise<number>((resolve, reject) => {
      const sentAt = performance.now();
      const timer = setTimeout(() => {
        this.pendingPings.delete(key);
        reject(new Error("MTP1 ping timed out"));
      }, 10_000);
      this.pendingPings.set(key, {
        sentAt,
        resolve: (rtt) => {
          clearTimeout(timer);
          resolve(rtt);
        },
        reject: (err) => {
          clearTimeout(timer);
          reject(err);
        },
      });
      this.sendFrame({ frameType: FRAME_TYPE.PING, flags: 0, streamId: 0, payload: nonce });
    });
  }

  async request(options: {
    method?: string;
    path: string;
    headers?: HeaderTuple[] | Record<string, string>;
    body?: Uint8Array | string;
    opKind?: OpKind;
    signal?: AbortSignal;
  }): Promise<{ status: number; headers: HeaderTuple[]; body: Uint8Array }> {
    await this.connect();
    const streamId = this.nextStreamId;
    this.nextStreamId += 2;
    const bodyBytes = typeof options.body === "string"
      ? textEncoder.encode(options.body)
      : options.body ?? new Uint8Array(0);
    this.txRawBytes += bodyBytes.length;
    const inlineCap = 64 * 1024;
    const inlineBody = bodyBytes.length <= inlineCap ? bodyBytes : new Uint8Array(0);
    const openPayload = encodeOpenReq({
      opKind: options.opKind ?? OP_KIND.RPC,
      method: options.method ?? "GET",
      pathAndQuery: options.path,
      headers: normalizeHeaders(options.headers),
      body: inlineBody,
    });

    return new Promise((resolve, reject) => {
      const onAbort = () => {
        if (!this.streams.has(streamId)) return;
        this.streams.delete(streamId);
        try {
          this.sendFrame({
            frameType: FRAME_TYPE.RESET,
            flags: FRAME_FLAG.ERROR,
            streamId,
            payload: encodeReset(0x01, "aborted"),
          });
        } catch {
        }
        reject(new Error("Request aborted"));
      };

      if (options.signal?.aborted) {
        onAbort();
        return;
      }

      options.signal?.addEventListener("abort", onAbort, { once: true });

      this.streams.set(streamId, {
        status: 200,
        headers: [],
        hasResponse: false,
        chunks: [],
        resolve: (value) => {
          options.signal?.removeEventListener("abort", onAbort);
          resolve(value);
        },
        reject: (err) => {
          options.signal?.removeEventListener("abort", onAbort);
          reject(err);
        },
      });

      this.sendFrame({
        frameType: FRAME_TYPE.OPEN_REQ,
        flags: bodyBytes.length <= inlineCap ? FRAME_FLAG.FIN : 0,
        streamId,
        payload: openPayload,
      });

      if (bodyBytes.length > inlineCap) {
        for (let offset = 0; offset < bodyBytes.length; offset += inlineCap) {
          const end = Math.min(offset + inlineCap, bodyBytes.length);
          const chunk = bodyBytes.subarray(offset, end);
          this.sendFrame({
            frameType: FRAME_TYPE.DATA,
            flags: end >= bodyBytes.length ? FRAME_FLAG.FIN | FRAME_FLAG.BINARY : FRAME_FLAG.BINARY,
            streamId,
            payload: chunk,
          });
        }
      }
    });
  }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    try {
      if (this.ws && this.ws.readyState === WebSocket.OPEN) {
        this.sendFrame({
          frameType: FRAME_TYPE.GOAWAY,
          flags: 0,
          streamId: 0,
          payload: encodeGoAway(Math.max(0, this.nextStreamId - 2), 0, "client closing"),
        });
      }
      this.ws?.close();
    } catch {
    }
    this.failAll(new Error("ChannelWsClient closed"));
  }
}
