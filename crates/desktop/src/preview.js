(() => {
  "use strict";
  const MAX_LOG_ENTRIES = 1000;
  const MAX_LOG_CHARS = 256000;
  const entryChars = (entry) => Object.values(entry).reduce((size, value) => size + (typeof value === "string" ? value.length : 32), 0);
  function logBuffer() {
    const rows = [];
    let dropped = 0, chars = 0, error = null;
    return {
      rows,
      get dropped() { return dropped; },
      get error() { return error; },
      push(entry) {
        const size = entryChars(entry);
        if (size > MAX_LOG_CHARS) {
          dropped += 1;
          error = { message: `日志条目有 ${size} 个字符，超过采集上限 ${MAX_LOG_CHARS}；未保存部分正文。请缩小页面日志后重新加载。` };
          return;
        }
        while (rows.length && (rows.length >= MAX_LOG_ENTRIES || chars + size > MAX_LOG_CHARS)) {
          chars -= entryChars(rows.shift());
          dropped += 1;
        }
        chars += size;
        rows.push(entry);
      },
      clear() { rows.length = 0; dropped = 0; chars = 0; error = null; },
    };
  }

  if (!window.__mutekiConsole) {
    const buffer = logBuffer();
    const normalizeLevel = (level) => {
      if (level === "debug" || level === "verbose") return "verbose";
      if (level === "warn" || level === "warning") return "warning";
      if (level === "error") return "error";
      return "info";
    };
    const recordConsole = (rawLevel, args, meta) => {
      try {
        const level = normalizeLevel(rawLevel);
        const rawText = args
          .map((item) => {
            if (typeof item === "string") return item;
            try {
              return JSON.stringify(item);
            } catch {
              return String(item);
            }
          })
          .join(" ");
        const now = new Date().toISOString();
        const url = (meta && meta.url) || location.href;
        const entry = {
          level,
          message: rawText,
          text: rawText,
          url: String(url),
          timestamp: now,
          at: now,
        };
        if (meta && typeof meta.line === "number") entry.line = meta.line;
        buffer.push(entry);
      } catch {
      }
    };
    Object.defineProperty(window, "__mutekiConsole", {
      value: buffer,
      configurable: false,
    });
    for (const [method, level] of [
      ["debug", "verbose"],
      ["log", "info"],
      ["info", "info"],
      ["warn", "warning"],
      ["error", "error"],
    ]) {
      const original = console[method];
      if (typeof original === "function") {
        console[method] = function (...args) {
          recordConsole(level, args);
          return original.apply(this, args);
        };
      }
    }
    addEventListener("error", (event) =>
      recordConsole("error", [event.message || "error"], {
        url: event.filename || location.href,
        line: typeof event.lineno === "number" ? event.lineno : undefined,
      })
    );
    addEventListener("unhandledrejection", (event) =>
      recordConsole("error", [
        String((event.reason && event.reason.message) || event.reason || "unhandledrejection"),
      ])
    );
  }

  if (!window.__mutekiNetwork) {
    const buffer = logBuffer();
    const MAX_DETAIL_TOTAL_CHARS = 4 * 1024 * 1024;
    const MAX_BODY_CHARS = 65536;
    const MAX_HEADER_VALUE_CHARS = 4096;
    const details = new Map();
    let detailChars = 0;
    let seq = 0;
    const seenResources = new Set();
    let seenChars = 0;

    const estimateDetailChars = (detail) => {
      if (!detail || typeof detail !== "object") return 0;
      let total = 32;
      for (const value of Object.values(detail)) {
        if (typeof value === "string") total += value.length;
        else if (value && typeof value === "object") {
          for (const [k, v] of Object.entries(value)) {
            total += String(k).length + String(v).length + 4;
          }
        }
      }
      return total;
    };

    const setDetail = (id, patch) => {
      try {
        if (!id || !patch || typeof patch !== "object") return;
        const prev = details.get(id);
        if (prev) detailChars -= estimateDetailChars(prev);
        const next = { ...(prev || {}), ...patch };
        const size = estimateDetailChars(next);
        if (size > MAX_DETAIL_TOTAL_CHARS) {
          if (prev) details.delete(id);
          return;
        }
        details.delete(id);
        while (details.size && detailChars + size > MAX_DETAIL_TOTAL_CHARS) {
          const oldestKey = details.keys().next().value;
          const oldestVal = details.get(oldestKey);
          details.delete(oldestKey);
          detailChars -= estimateDetailChars(oldestVal);
        }
        details.set(id, next);
        detailChars += size;
      } catch {
      }
    };

    const clipText = (str) => {
      const text = typeof str === "string" ? str : String(str ?? "");
      if (text.length > MAX_BODY_CHARS) {
        return { text: text.slice(0, MAX_BODY_CHARS), bytes: text.length, truncated: true };
      }
      return { text, bytes: text.length, truncated: false };
    };

    const isTextContentType = (ct) => {
      if (!ct) return true;
      const lower = String(ct).toLowerCase();
      if (lower.includes("text/event-stream")) return false;
      return /(?:json|text\/|xml|javascript|ecmascript|x-www-form-urlencoded|graphql)/i.test(lower);
    };

    const clipHeaderVal = (v) => {
      const s = String(v ?? "");
      return s.length > MAX_HEADER_VALUE_CHARS ? `${s.slice(0, MAX_HEADER_VALUE_CHARS)}…` : s;
    };

    const serializeHeaders = (headersLike) => {
      if (!headersLike) return undefined;
      const out = {};
      let count = 0;
      const add = (k, v) => {
        const key = String(k || "").trim().toLowerCase();
        if (!key) return;
        out[key] = out[key] ? clipHeaderVal(`${out[key]}, ${v}`) : clipHeaderVal(v);
        count += 1;
      };
      try {
        if (typeof headersLike === "string") {
          for (const line of headersLike.split(/\r?\n/)) {
            const idx = line.indexOf(":");
            if (idx > 0) add(line.slice(0, idx), line.slice(idx + 1).trim());
          }
        } else if (typeof Headers !== "undefined" && headersLike instanceof Headers) {
          headersLike.forEach((v, k) => add(k, v));
        } else if (Array.isArray(headersLike)) {
          for (const pair of headersLike) {
            if (Array.isArray(pair) && pair.length >= 2) add(pair[0], pair[1]);
          }
        } else if (typeof headersLike === "object") {
          for (const [k, v] of Object.entries(headersLike)) {
            if (v !== undefined && v !== null) add(k, v);
          }
        }
      } catch {
      }
      return count > 0 ? out : undefined;
    };

    const serializeRequestBody = (body) => {
      if (body === undefined || body === null) return undefined;
      try {
        if (typeof body === "string") return clipText(body);
        if (typeof URLSearchParams !== "undefined" && body instanceof URLSearchParams) {
          return clipText(body.toString());
        }
        if (typeof FormData !== "undefined" && body instanceof FormData) {
          const parts = [];
          body.forEach((val, key) => {
            if (typeof File !== "undefined" && val instanceof File) {
              parts.push(`${key}=[File ${val.name || ""} ${val.size || 0} ${val.type || ""}]`);
            } else if (typeof Blob !== "undefined" && val instanceof Blob) {
              parts.push(`${key}=[Blob ${val.size || 0} ${val.type || ""}]`);
            } else {
              parts.push(`${key}=${String(val)}`);
            }
          });
          return clipText(parts.join("&"));
        }
        if (typeof Blob !== "undefined" && body instanceof Blob) {
          const s = `[binary ${body.size || 0} bytes${body.type ? ` ${body.type}` : ""}]`;
          return { text: s, bytes: body.size || s.length, truncated: false };
        }
        if (typeof ArrayBuffer !== "undefined" && (body instanceof ArrayBuffer || ArrayBuffer.isView(body))) {
          const len = body.byteLength || 0;
          const s = `[binary ${len} bytes]`;
          return { text: s, bytes: len, truncated: false };
        }
        return clipText(String(body));
      } catch {
        return undefined;
      }
    };

    const resolveUrl = (input) => {
      try {
        if (!input) return location.href;
        if (typeof input === "string") return new URL(input, location.href).href;
        if (typeof URL !== "undefined" && input instanceof URL) return input.href;
        if (typeof input === "object" && typeof input.url === "string") {
          return new URL(input.url, location.href).href;
        }
        return String(input);
      } catch {
        return String(input || location.href);
      }
    };
    const recordNetwork = (entry) => {
      try {
        const status = Number(entry.status) || 0;
        const now = entry.timestamp || new Date().toISOString();
        const id = ++seq;
        const item = {
          id,
          method: String(entry.method || "GET").toUpperCase(),
          url: String(entry.url || location.href),
          status,
          statusText: String(entry.statusText || ""),
          ok: typeof entry.ok === "boolean" ? entry.ok : status >= 200 && status < 300,
          duration: Math.max(0, Math.round(Number(entry.duration) || 0)),
          initiatorType: String(entry.initiatorType || "other"),
          timestamp: now,
          at: now,
        };
        if (entry.error) item.error = String(entry.error);
        buffer.push(item);
        return id;
      } catch {
        return 0;
      }
    };

    Object.defineProperty(window, "__mutekiNetwork", {
      value: {
        rows: buffer.rows,
        get dropped() { return buffer.dropped; },
        get error() { return buffer.error; },
        detail(id) { return details.get(id) || null; },
        record: recordNetwork,
        clear() {
          buffer.clear();
          details.clear();
          detailChars = 0;
          seenResources.clear();
          seenChars = 0;
        },
      },
      configurable: false,
    });

    if (typeof window.fetch === "function") {
      const originalFetch = window.fetch.bind(window);
      window.fetch = async function (...args) {
        const [input, init] = args;
        const method = String(
          (init && init.method) || (input && typeof input === "object" && input.method) || "GET"
        ).toUpperCase();
        const url = resolveUrl(input);
        const reqHeaders = serializeHeaders((init && init.headers) || (input && typeof input === "object" && input.headers));
        const reqBodyMeta = init && init.body !== undefined ? serializeRequestBody(init.body) : undefined;
        let reqClone = null;
        if (!reqBodyMeta && typeof Request !== "undefined" && input instanceof Request && input.body && !input.bodyUsed && typeof input.clone === "function") {
          try { reqClone = input.clone(); } catch {}
        }
        const buildReqPatch = () => {
          const patch = {};
          if (reqHeaders) patch.requestHeaders = reqHeaders;
          if (reqBodyMeta) {
            patch.requestBody = reqBodyMeta.text;
            patch.requestBodyBytes = reqBodyMeta.bytes;
            patch.requestBodyTruncated = reqBodyMeta.truncated;
          }
          return patch;
        };
        const started = typeof performance !== "undefined" ? performance.now() : Date.now();
        const timestamp = new Date().toISOString();
        try {
          const response = await originalFetch(...args);
          const ended = typeof performance !== "undefined" ? performance.now() : Date.now();
          const id = recordNetwork({
            method,
            url: response && response.url ? response.url : url,
            status: response ? response.status : 0,
            statusText: (response && response.statusText) || "",
            ok: Boolean(response && response.ok),
            duration: ended - started,
            initiatorType: "fetch",
            timestamp,
          });
          const detailPatch = buildReqPatch();
          const respHeaders = serializeHeaders(response && response.headers);
          if (respHeaders) detailPatch.responseHeaders = respHeaders;
          const ct = (respHeaders && respHeaders["content-type"]) || (response && response.headers && typeof response.headers.get === "function" ? response.headers.get("content-type") || "" : "");
          if (response && response.type !== "opaque" && typeof response.clone === "function") {
            if (isTextContentType(ct)) {
              try {
                const clone = response.clone();
                const contentLen = Number((respHeaders && respHeaders["content-length"]) || 0);
                if (contentLen > 2 * 1024 * 1024 && clone.body && typeof clone.body.getReader === "function") {
                  void (async () => {
                    try {
                      const reader = clone.body.getReader();
                      const decoder = new TextDecoder("utf-8", { fatal: false });
                      let text = "";
                      while (text.length < MAX_BODY_CHARS) {
                        const { done, value } = await reader.read();
                        if (done) break;
                        if (value) text += decoder.decode(value, { stream: true });
                      }
                      text += decoder.decode();
                      void reader.cancel().catch(() => {});
                      setDetail(id, {
                        responseBody: text.slice(0, MAX_BODY_CHARS),
                        responseBodyBytes: contentLen,
                        responseBodyTruncated: true,
                      });
                    } catch {}
                  })();
                } else {
                  void clone.text().then((txt) => {
                    const clipped = clipText(txt);
                    setDetail(id, {
                      responseBody: clipped.text,
                      responseBodyBytes: clipped.bytes,
                      responseBodyTruncated: clipped.truncated,
                    });
                  }).catch(() => {});
                }
              } catch {}
            } else if (ct) {
              detailPatch.responseBodySkipped = ct;
            }
          }
          if (Object.keys(detailPatch).length > 0) setDetail(id, detailPatch);
          if (reqClone) {
            void reqClone.text().then((txt) => {
              if (!txt) return;
              const clipped = clipText(txt);
              setDetail(id, {
                requestBody: clipped.text,
                requestBodyBytes: clipped.bytes,
                requestBodyTruncated: clipped.truncated,
              });
            }).catch(() => {});
          }
          return response;
        } catch (error) {
          const ended = typeof performance !== "undefined" ? performance.now() : Date.now();
          const id = recordNetwork({
            method,
            url,
            status: 0,
            statusText: "",
            ok: false,
            duration: ended - started,
            initiatorType: "fetch",
            timestamp,
            error: (error && error.message) || String(error || "fetch failed"),
          });
          const detailPatch = buildReqPatch();
          if (Object.keys(detailPatch).length > 0) setDetail(id, detailPatch);
          throw error;
        }
      };
    }

    if (typeof window.XMLHttpRequest === "function") {
      const xhrMeta = new WeakMap();
      const origOpen = XMLHttpRequest.prototype.open;
      const origSetRequestHeader = XMLHttpRequest.prototype.setRequestHeader;
      const origSend = XMLHttpRequest.prototype.send;
      XMLHttpRequest.prototype.open = function (method, url, ...rest) {
        try {
          xhrMeta.set(this, {
            method: String(method || "GET").toUpperCase(),
            url: resolveUrl(url),
            reqHeaders: {},
            reqBody: undefined,
          });
        } catch {
        }
        return origOpen.call(this, method, url, ...rest);
      };
      XMLHttpRequest.prototype.setRequestHeader = function (name, value) {
        try {
          const meta = xhrMeta.get(this);
          if (meta) {
            const key = String(name || "").trim().toLowerCase();
            if (key) {
              meta.reqHeaders[key] = meta.reqHeaders[key]
                ? clipHeaderVal(`${meta.reqHeaders[key]}, ${value}`)
                : clipHeaderVal(value);
            }
          }
        } catch {
        }
        return origSetRequestHeader.call(this, name, value);
      };
      XMLHttpRequest.prototype.send = function (...args) {
        let finishRequest;
        try {
          const meta = xhrMeta.get(this) || { method: "GET", url: location.href, reqHeaders: {} };
          if (args.length > 0 && args[0] !== undefined) {
            meta.reqBody = serializeRequestBody(args[0]);
          }
          const started = typeof performance !== "undefined" ? performance.now() : Date.now();
          const timestamp = new Date().toISOString();
          let recorded = false;
          const finish = (errText) => {
            if (recorded) return;
            recorded = true;
            for (const [name, listener] of listeners) this.removeEventListener(name, listener, true);
            const ended = typeof performance !== "undefined" ? performance.now() : Date.now();
            const sameRequest = xhrMeta.get(this) === meta;
            const status = sameRequest ? Number(this.status) || 0 : 0;
            const id = recordNetwork({
              method: meta.method,
              url: sameRequest ? this.responseURL || meta.url : meta.url,
              status,
              statusText: sameRequest ? this.statusText || "" : "",
              ok: status >= 200 && status < 300,
              duration: ended - started,
              initiatorType: "xmlhttprequest",
              timestamp,
              error: errText || (!sameRequest ? "xhr reused before completion was recorded" : status === 0 ? "xhr failed" : undefined),
            });
            const detailPatch = {};
            if (meta.reqHeaders && Object.keys(meta.reqHeaders).length > 0) {
              detailPatch.requestHeaders = meta.reqHeaders;
            }
            if (meta.reqBody) {
              detailPatch.requestBody = meta.reqBody.text;
              detailPatch.requestBodyBytes = meta.reqBody.bytes;
              detailPatch.requestBodyTruncated = meta.reqBody.truncated;
            }
            if (sameRequest) {
              try {
                const rawHdrs = typeof this.getAllResponseHeaders === "function" ? this.getAllResponseHeaders() : "";
                const respHeaders = serializeHeaders(rawHdrs);
                if (respHeaders) detailPatch.responseHeaders = respHeaders;
                const ct = (respHeaders && respHeaders["content-type"]) || "";
                const rt = this.responseType || "";
                if (rt === "" || rt === "text") {
                  if (isTextContentType(ct)) {
                    const txt = typeof this.responseText === "string" ? this.responseText : "";
                    if (txt.length > 0 || status > 0) {
                      const clipped = clipText(txt);
                      detailPatch.responseBody = clipped.text;
                      detailPatch.responseBodyBytes = clipped.bytes;
                      detailPatch.responseBodyTruncated = clipped.truncated;
                    }
                  } else if (ct) {
                    detailPatch.responseBodySkipped = ct;
                  }
                } else if (rt === "json") {
                  if (this.response !== undefined && this.response !== null) {
                    const clipped = clipText(JSON.stringify(this.response));
                    detailPatch.responseBody = clipped.text;
                    detailPatch.responseBodyBytes = clipped.bytes;
                    detailPatch.responseBodyTruncated = clipped.truncated;
                  }
                } else if (ct || rt) {
                  detailPatch.responseBodySkipped = ct || rt;
                }
              } catch {
              }
            }
            if (Object.keys(detailPatch).length > 0) setDetail(id, detailPatch);
          };
          finishRequest = finish;
          const listeners = [["loadend", () => finish(undefined)], ["error", () => finish("network error")], ["abort", () => finish("aborted")], ["timeout", () => finish("timeout")]];
          for (const [name, listener] of listeners) this.addEventListener(name, listener, { once: true, capture: true });
        } catch {
        }
        try { return origSend.apply(this, args); }
        catch (error) {
          finishRequest?.((error && error.message) || "xhr send failed");
          throw error;
        }
      };
    }

    const recordResourceEntry = (entry) => {
      try {
        if (!entry || !entry.name) return;
        const initiator = String(entry.initiatorType || "resource").toLowerCase();
        if (initiator === "fetch" || initiator === "xmlhttprequest") return;
        const key = `${initiator}:${entry.name}:${Math.round(entry.startTime || 0)}`;
        if (seenResources.has(key)) return;
        if (key.length <= MAX_LOG_CHARS) {
          while (seenResources.size && (seenResources.size >= MAX_LOG_ENTRIES || seenChars + key.length > MAX_LOG_CHARS)) {
            const oldest = seenResources.values().next().value;
            seenResources.delete(oldest);
            seenChars -= oldest.length;
          }
          seenResources.add(key);
          seenChars += key.length;
        }
        const originTime =
          typeof performance !== "undefined" && typeof performance.timeOrigin === "number"
            ? performance.timeOrigin
            : Date.now();
        const timestamp = new Date(originTime + (Number(entry.startTime) || 0)).toISOString();
        const status =
          typeof entry.responseStatus === "number" && entry.responseStatus > 0
            ? entry.responseStatus
            : 0;
        recordNetwork({
          method: "GET",
          url: entry.name,
          status,
          statusText: "",
          ok: status >= 200 && status < 400,
          duration: entry.duration || 0,
          initiatorType: initiator,
          timestamp,
        });
      } catch {
      }
    };

    try {
      if (typeof performance !== "undefined" && typeof performance.getEntriesByType === "function") {
        for (const entry of performance.getEntriesByType("resource")) {
          recordResourceEntry(entry);
        }
      }
      if (typeof PerformanceObserver === "function") {
        const observer = new PerformanceObserver((list) => {
          for (const entry of list.getEntries()) {
            recordResourceEntry(entry);
          }
        });
        observer.observe({ entryTypes: ["resource"] });
      }
    } catch {
    }
  }
})();
