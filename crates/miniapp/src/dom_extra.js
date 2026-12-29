// Extensões do DOM mínimo: matchMedia/rAF, Canvas 2D, fetch/XHR,
// WebSocket/EventSource/clipboard, observers e utilitários web
// comuns. Incluído no bootstrap do motor (engine.rs), antes dos
// shims de WebAudio/WebGL e dos scripts da página. Sem acesso a
// arquivo/processo: rede só via __net_*/__ws_*/__sse_* (o Rust
// executa com same-host/CORS, TLS pinado anti-SSRF, tetos e o jar
// de cookies da origem compartilhado fetch/WS/SSE) e clipboard só
// via __clipboard_* (host copia/lê de verdade, com permissão).

// ---- viewport / matchMedia / rAF -------------------------------------------
var __dom_rects = {};
var __dom_mqls = [];
var __dom_raf = [];
var __dom_raf_seq = 1;
window.innerWidth = __dom_media.width;
window.innerHeight = __dom_media.height;
window.devicePixelRatio = 1;
window.outerWidth = __dom_media.width;
window.outerHeight = __dom_media.height;

function __dom_media_feature(feature) {
  var m = /^\s*\(\s*([a-z-]+)\s*(?::\s*([^)]+))?\)\s*$/.exec(feature);
  if (!m) return false;
  var name = m[1], value = (m[2] || "").trim();
  var num = parseFloat(value);
  if (value.indexOf("em") >= 0 && value.indexOf("rem") < 0) num *= 16;
  if (value.indexOf("rem") >= 0) num *= 16;
  switch (name) {
    case "min-width": return window.innerWidth >= num;
    case "max-width": return window.innerWidth <= num;
    case "width": return Math.abs(window.innerWidth - num) < 0.5;
    case "min-height": return window.innerHeight >= num;
    case "max-height": return window.innerHeight <= num;
    case "height": return Math.abs(window.innerHeight - num) < 0.5;
    case "orientation":
      return value === (window.innerHeight >= window.innerWidth ? "portrait" : "landscape");
    case "prefers-color-scheme": return value === __dom_media.colorScheme;
    case "prefers-reduced-motion":
      return value === "reduce" ? !!__dom_media.reducedMotion : !__dom_media.reducedMotion;
    case "hover": return value === "hover" || value === "";
    case "pointer": return value === "fine" || value === "coarse";
    default: return false;
  }
}
function __dom_media_matches(query) {
  return String(query).split(",").some(function (part) {
    part = part.trim().toLowerCase();
    var negate = false;
    if (part.indexOf("not ") === 0) { negate = true; part = part.slice(4).trim(); }
    if (part.indexOf("only ") === 0) part = part.slice(5).trim();
    var result = true;
    if (part.charAt(0) !== "(") {
      var type = part.split(/[\s(]/)[0];
      result = type === "screen" || type === "all" || type === "";
      part = part.slice(type.length).trim();
      if (part.indexOf("and ") === 0) part = part.slice(4).trim();
    }
    if (result && part) {
      result = part.split(" or ").some(function (orPart) {
        return orPart.split(" and ").every(__dom_media_feature);
      });
    }
    return result !== negate;
  });
}
function matchMedia(query) {
  var mql = {
    media: String(query),
    matches: __dom_media_matches(query),
    _listeners: [],
    addEventListener: function (type, fn) {
      if (type === "change") mql._listeners.push(fn);
    },
    removeEventListener: function (type, fn) {
      mql._listeners = mql._listeners.filter(function (f) { return f !== fn; });
    },
    addListener: function (fn) { mql._listeners.push(fn); },
    removeListener: function (fn) { mql.removeEventListener("change", fn); },
    dispatchEvent: function () { return true; }
  };
  __dom_mqls.push(mql);
  return mql;
}
window.matchMedia = matchMedia;

function __dom_set_media(width, height, scheme) {
  window.innerWidth = width;
  window.innerHeight = height;
  window.outerWidth = width;
  window.outerHeight = height;
  __dom_media.width = width;
  __dom_media.height = height;
  if (scheme) __dom_media.colorScheme = scheme;
  __dom_mqls.forEach(function (mql) {
    var now = __dom_media_matches(mql.media);
    if (now !== mql.matches) {
      mql.matches = now;
      mql._listeners.slice().forEach(function (fn) {
        try { fn({ matches: now, media: mql.media }); } catch (e) {}
      });
    }
  });
  __dom_fire_window("resize");
}
function __dom_set_rects(raw) {
  try { __dom_rects = JSON.parse(raw); } catch (e) {}
}

var __dom_window_listeners = {};
function __dom_fire_window(type, event) {
  var list = (__dom_window_listeners[type] || []).slice();
  list.forEach(function (fn) {
    try { fn(event || { type: type }); } catch (e) {}
  });
}
window.addEventListener = function (type, fn) {
  (__dom_window_listeners[type] = __dom_window_listeners[type] || []).push(fn);
  if (document._listeners && (type === "DOMContentLoaded" || type === "load")) {
    document.addEventListener(type, fn);
  }
};
window.removeEventListener = function (type, fn) {
  var list = __dom_window_listeners[type] || [];
  __dom_window_listeners[type] = list.filter(function (f) { return f !== fn; });
};
window.dispatchEvent = function (event) {
  __dom_fire_window(event.type, event);
  return true;
};

function requestAnimationFrame(fn) {
  var id = __dom_raf_seq++;
  __dom_raf.push({ id: id, fn: fn });
  return id;
}
function cancelAnimationFrame(id) {
  __dom_raf = __dom_raf.filter(function (r) { return r.id !== id; });
}
window.requestAnimationFrame = requestAnimationFrame;
window.cancelAnimationFrame = cancelAnimationFrame;
var performance = {
  now: function () { return __dom_now; },
  timeOrigin: 0
};
window.performance = performance;
if (typeof queueMicrotask !== "function") {
  var queueMicrotask = function (fn) { Promise.resolve().then(fn); };
  window.queueMicrotask = queueMicrotask;
}
// rAF roda junto do tick do motor (depois dos timers).
var __dom_tick_base = __dom_tick;
__dom_tick = function (now) {
  __dom_tick_base(now);
  var callbacks = __dom_raf;
  __dom_raf = [];
  callbacks.forEach(function (r) {
    try { r.fn(now); } catch (e) {}
  });
};

// Ativação do usuário (gate de clipboard): clique/tecla via UI.
if (typeof __dom_dispatch === "function") {
  var __dom_dispatch_base = __dom_dispatch;
  __dom_dispatch = function (node, type, value, offsetX, offsetY) {
    if (type === "click" || type === "keydown" || type === "pointerdown" ||
        type === "touchstart") {
      __dom_last_activation = __dom_now;
    }
    return __dom_dispatch_base(node, type, value, offsetX, offsetY);
  };
}

// ---- eventos / utilitários --------------------------------------------------
function Event(type, options) {
  this.type = String(type);
  this.bubbles = !!(options && options.bubbles);
  this.cancelable = !!(options && options.cancelable);
  this.defaultPrevented = false;
  this.target = null;
  this.currentTarget = null;
}
Event.prototype.preventDefault = function () { this.defaultPrevented = true; };
Event.prototype.stopPropagation = function () {};
Event.prototype.stopImmediatePropagation = function () {};
function CustomEvent(type, options) {
  Event.call(this, type, options);
  this.detail = options ? options.detail : null;
}
CustomEvent.prototype = Object.create(Event.prototype);
function MouseEvent(type, options) {
  Event.call(this, type, options);
  options = options || {};
  this.clientX = options.clientX || 0;
  this.clientY = options.clientY || 0;
  this.button = options.button || 0;
}
MouseEvent.prototype = Object.create(Event.prototype);
function KeyboardEvent(type, options) {
  Event.call(this, type, options);
  options = options || {};
  this.key = options.key || "";
  this.code = options.code || "";
}
KeyboardEvent.prototype = Object.create(Event.prototype);
window.Event = Event;
window.CustomEvent = CustomEvent;
window.MouseEvent = MouseEvent;
window.KeyboardEvent = KeyboardEvent;

function atob(input) {
  var chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  var str = String(input).replace(/=+$/, "");
  var output = "";
  var buffer = 0, bits = 0;
  for (var i = 0; i < str.length; i++) {
    var value = chars.indexOf(str.charAt(i));
    if (value < 0) throw new Error("atob: caractere inválido");
    buffer = (buffer << 6) | value;
    bits += 6;
    if (bits >= 8) {
      bits -= 8;
      output += String.fromCharCode((buffer >> bits) & 0xff);
    }
  }
  return output;
}
function btoa(input) {
  var chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  var str = String(input);
  var output = "";
  for (var i = 0; i < str.length; i += 3) {
    var a = str.charCodeAt(i);
    var b = i + 1 < str.length ? str.charCodeAt(i + 1) : 0;
    var c = i + 2 < str.length ? str.charCodeAt(i + 2) : 0;
    if (a > 255 || b > 255 || c > 255) throw new Error("btoa: fora de Latin1");
    output += chars.charAt(a >> 2);
    output += chars.charAt(((a & 3) << 4) | (b >> 4));
    output += i + 1 < str.length ? chars.charAt(((b & 15) << 2) | (c >> 6)) : "=";
    output += i + 2 < str.length ? chars.charAt(c & 63) : "=";
  }
  return output;
}
window.atob = atob;
window.btoa = btoa;

function TextEncoder() {}
TextEncoder.prototype.encode = function (text) {
  var utf8 = unescape(encodeURIComponent(String(text)));
  var bytes = new Uint8Array(utf8.length);
  for (var i = 0; i < utf8.length; i++) bytes[i] = utf8.charCodeAt(i);
  return bytes;
};
function TextDecoder() {}
TextDecoder.prototype.decode = function (bytes) {
  var view = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes || []);
  var binary = "";
  for (var i = 0; i < view.length; i++) binary += String.fromCharCode(view[i]);
  try { return decodeURIComponent(escape(binary)); } catch (e) { return binary; }
};
window.TextEncoder = TextEncoder;
window.TextDecoder = TextDecoder;

function URLSearchParams(init) {
  this._params = [];
  if (typeof init === "string") {
    var query = init.charAt(0) === "?" ? init.slice(1) : init;
    if (query) {
      var self = this;
      query.split("&").forEach(function (pair) {
        var idx = pair.indexOf("=");
        var key = idx >= 0 ? pair.slice(0, idx) : pair;
        var value = idx >= 0 ? pair.slice(idx + 1) : "";
        self._params.push([
          decodeURIComponent(key.replace(/\+/g, " ")),
          decodeURIComponent(value.replace(/\+/g, " "))
        ]);
      });
    }
  } else if (init && typeof init === "object") {
    var self2 = this;
    Object.keys(init).forEach(function (k) { self2._params.push([k, String(init[k])]); });
  }
}
URLSearchParams.prototype.get = function (name) {
  for (var i = 0; i < this._params.length; i++) {
    if (this._params[i][0] === name) return this._params[i][1];
  }
  return null;
};
URLSearchParams.prototype.getAll = function (name) {
  return this._params.filter(function (p) { return p[0] === name; })
    .map(function (p) { return p[1]; });
};
URLSearchParams.prototype.has = function (name) { return this.get(name) !== null; };
URLSearchParams.prototype.set = function (name, value) {
  this.delete(name);
  this._params.push([String(name), String(value)]);
};
URLSearchParams.prototype.append = function (name, value) {
  this._params.push([String(name), String(value)]);
};
URLSearchParams.prototype.delete = function (name) {
  this._params = this._params.filter(function (p) { return p[0] !== name; });
};
URLSearchParams.prototype.forEach = function (fn) {
  this._params.forEach(function (p) { fn(p[1], p[0]); });
};
URLSearchParams.prototype.toString = function () {
  return this._params.map(function (p) {
    return encodeURIComponent(p[0]) + "=" + encodeURIComponent(p[1]);
  }).join("&");
};
window.URLSearchParams = URLSearchParams;

function URL(url, base) {
  var raw = String(url);
  if (base && !/^[a-z][a-z0-9+.-]*:/i.test(raw)) {
    var baseUrl = new URL(base);
    raw = raw.charAt(0) === "/"
      ? baseUrl.origin + raw
      : baseUrl.origin + baseUrl.pathname.replace(/[^/]*$/, "") + raw;
  }
  var m = /^([a-z][a-z0-9+.-]*:)\/\/([^/?#]*)([^?#]*)(\?[^#]*)?(#.*)?$/i.exec(raw);
  if (!m) throw new TypeError("URL inválida: " + raw);
  this.protocol = m[1].toLowerCase();
  this.host = m[2];
  this.hostname = m[2].split(":")[0];
  this.port = m[2].indexOf(":") >= 0 ? m[2].split(":")[1] : "";
  this.origin = this.protocol + "//" + this.host;
  this.pathname = m[3] || "/";
  this.search = m[4] || "";
  this.hash = m[5] || "";
  this.searchParams = new URLSearchParams(this.search);
  this.href = raw;
}
URL.prototype.toString = function () { return this.href; };
window.URL = URL;

// Clipboard real: writeText/readText enfileiram p/ o host
// (pump_clipboard_host no frame) e a Promise só resolve com o
// resultado real — nunca finge. Leitura passa pelo gate de
// permissão/foco/ativação do Rust (clipboard.rs); sem host ligado
// rejeita NotSupportedError no pump/close, nunca resolve "".
// (Telegram.WebApp.readTextFromClipboard é outra rota, da ponte.)
// Vibrate: chama o host de plataforma (__vibrate nativo); sem
// vibrador devolve false honesto.
var __clipboard_requests = [];
var __clipboard_pending = {};
var __clipboard_seq = 1;
function __clipboard_take() {
  var out = JSON.stringify(__clipboard_requests);
  __clipboard_requests = [];
  return out;
}
function __clipboard_resolve(id, ok, errorName, message, text) {
  var pending = __clipboard_pending[id];
  delete __clipboard_pending[id];
  if (!pending) return;
  if (ok) pending.resolve(text === undefined ? undefined : text);
  else {
    var err = new Error(message || "clipboard falhou");
    err.name = errorName || "NotAllowedError";
    pending.reject(err);
  }
}
var __dom_focused = true;
var __dom_last_activation = -1e18;
document.hasFocus = function () { return __dom_focused; };
function __dom_set_focused(focused) { __dom_focused = !!focused; }
function __dom_note_activation() { __dom_last_activation = __dom_now; }
function __clipboard_not_supported(what) {
  return new Promise(function (resolve, reject) {
    var err = new Error(what + " não suportado neste cliente mini app");
    err.name = "NotSupportedError";
    reject(err);
  });
}
function ClipboardItem(items) {
  this._items = items || {};
  this.types = Object.keys(this._items);
}
ClipboardItem.prototype.getType = function (type) {
  var value = this._items[type];
  if (value === undefined) {
    var err = new Error("ClipboardItem sem o tipo " + type);
    err.name = "NotFoundError";
    return Promise.reject(err);
  }
  return Promise.resolve(value).then(function (v) {
    return v instanceof Blob ? v : new Blob([String(v)], { type: type });
  });
};
window.ClipboardItem = ClipboardItem;
navigator.clipboard = {
  writeText: function (text) {
    var id = __clipboard_seq++;
    __clipboard_requests.push({ op: "write", id: id, text: String(text) });
    return new Promise(function (resolve, reject) {
      __clipboard_pending[id] = { resolve: resolve, reject: reject };
    });
  },
  readText: function () {
    var id = __clipboard_seq++;
    __clipboard_requests.push({
      op: "read", id: id, focused: !!__dom_focused,
      userActivation: (__dom_now - __dom_last_activation) <= 5000
    });
    return new Promise(function (resolve, reject) {
      __clipboard_pending[id] = { resolve: resolve, reject: reject };
    });
  },
  write: function (items) {
    var list = items || [];
    for (var i = 0; i < list.length; i++) {
      var item = list[i];
      if (item && item._items && item._items["text/plain"] !== undefined) {
        return Promise.resolve(item._items["text/plain"]).then(function (v) {
          if (v instanceof Blob) return v.text();
          return String(v);
        }).then(function (text) {
          return navigator.clipboard.writeText(text);
        });
      }
    }
    return __clipboard_not_supported("navigator.clipboard.write sem text/plain");
  },
  read: function () {
    return navigator.clipboard.readText().then(function (text) {
      return [new ClipboardItem({
        "text/plain": new Blob([text], { type: "text/plain" })
      })];
    });
  }
};
navigator.vibrate = function (pattern) {
  if (typeof __vibrate !== "function") return false;
  var list = Array.isArray(pattern) ? pattern : [pattern];
  var nums = list.map(function (v) {
    var n = Math.floor(Number(v) || 0);
    return n < 0 ? 0 : n;
  });
  try { return !!__vibrate(JSON.stringify(nums)); } catch (e) { return false; }
};
// document.cookie: jar da origem no Rust (só sem HttpOnly no
// getter; setter validado pelo jar). Sem origem/host, "" honesto.
Object.defineProperty(document, "cookie", {
  get: function () {
    return typeof __cookie_get === "function" ? __cookie_get() : "";
  },
  set: function (value) {
    if (typeof __cookie_set === "function") __cookie_set(String(value));
  }
});
navigator.onLine = true;
navigator.platform = "telegram-rust";
var history = {
  state: null,
  length: 1,
  pushState: function (state) { this.state = state; this.length++; },
  replaceState: function (state) { this.state = state; },
  back: function () {}, forward: function () {}, go: function () {}
};
window.history = history;
location.assign = function () {
  throw new Error("navegação de página não suportada no mini app; use Telegram.WebApp.openLink");
};
location.replace = location.assign;
location.search = "";
location.pathname = "/";
location.origin = (typeof __dom_origin === "string") ? __dom_origin : "";
location.protocol = "https:";
location.host = location.origin.replace(/^https:\/\//, "");
location.hostname = location.host.split(":")[0];
location.href = location.origin ? location.origin + "/" : "";

// ---- WebSocket / EventSource -------------------------------------------------
// Filas __ws_requests/__sse_requests drenadas pelo motor no sync;
// eventos voltam por __ws_dispatch/__sse_dispatch (JSON). O Rust
// (websocket.rs/sse.rs) faz TLS pinado anti-SSRF, só wss:// e
// https://, com Origin da página e cookies do jar da origem
// (WS sempre credenciado como no navegador; EventSource conforme
// withCredentials).
var __ws_requests = [];
var __ws_sockets = {};
var __ws_seq = 1;
function __ws_take() {
  var out = JSON.stringify(__ws_requests);
  __ws_requests = [];
  return out;
}
function __ws_b64(bytes) {
  var chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  var out = "";
  for (var i = 0; i < bytes.length; i += 3) {
    var a = bytes[i], b = i + 1 < bytes.length ? bytes[i + 1] : 0,
        c = i + 2 < bytes.length ? bytes[i + 2] : 0;
    out += chars[a >> 2] + chars[((a & 3) << 4) | (b >> 4)] +
      (i + 1 < bytes.length ? chars[((b & 15) << 2) | (c >> 6)] : "=") +
      (i + 2 < bytes.length ? chars[c & 63] : "=");
  }
  return out;
}
function __ws_resolve_url(url, scheme) {
  url = String(url);
  if (/^[a-z][a-z0-9+.-]*:/i.test(url)) return url;
  if (url.indexOf("//") === 0) return scheme + ":" + url;
  if (!location.origin) return url;
  var base = location.origin.replace(/^https:/, scheme + ":");
  return url.charAt(0) === "/" ? base + url : base + "/" + url;
}
function __ws_fire(sock, type, event) {
  event.type = type;
  event.target = sock;
  event.currentTarget = sock;
  var handler = sock["on" + type];
  if (typeof handler === "function") {
    try { handler.call(sock, event); } catch (e) {}
  }
  ((sock._listeners && sock._listeners[type]) || []).slice()
    .forEach(function (fn) { try { fn.call(sock, event); } catch (e) {} });
}
function WebSocket(url, protocols) {
  var resolved = __ws_resolve_url(url, "wss");
  if (resolved.indexOf("wss://") !== 0) {
    var err = new Error("WebSocket: só wss:// neste cliente mini app");
    err.name = "SyntaxError";
    throw err;
  }
  var list = [];
  if (typeof protocols === "string") list = [protocols];
  else if (protocols && protocols.length) {
    for (var i = 0; i < protocols.length; i++) list.push(String(protocols[i]));
  }
  this._id = __ws_seq++;
  this.url = resolved;
  this.readyState = 0;
  this.protocol = "";
  this.extensions = "";
  this.bufferedAmount = 0;
  this.binaryType = "blob";
  this.onopen = null;
  this.onmessage = null;
  this.onerror = null;
  this.onclose = null;
  this._listeners = {};
  __ws_sockets[this._id] = this;
  __ws_requests.push({ op: "open", id: this._id, url: resolved, protocols: list });
}
WebSocket.CONNECTING = 0;
WebSocket.OPEN = 1;
WebSocket.CLOSING = 2;
WebSocket.CLOSED = 3;
WebSocket.prototype.CONNECTING = 0;
WebSocket.prototype.OPEN = 1;
WebSocket.prototype.CLOSING = 2;
WebSocket.prototype.CLOSED = 3;
WebSocket.prototype.addEventListener = function (type, fn) {
  (this._listeners[type] = this._listeners[type] || []).push(fn);
};
WebSocket.prototype.removeEventListener = function (type, fn) {
  this._listeners[type] = (this._listeners[type] || [])
    .filter(function (f) { return f !== fn; });
};
WebSocket.prototype.send = function (data) {
  if (this.readyState === 0) {
    var err = new Error("WebSocket ainda conectando");
    err.name = "InvalidStateError";
    throw err;
  }
  if (this.readyState !== 1) return; // fechando/fechado: spec descarta
  if (typeof data === "string") {
    this.bufferedAmount += data.length;
    __ws_requests.push({ op: "sendText", id: this._id, text: data });
    return;
  }
  var bytes = null;
  if (data instanceof ArrayBuffer) bytes = new Uint8Array(data);
  else if (ArrayBuffer.isView(data)) {
    bytes = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  } else if (data && (data._bytes instanceof Uint8Array ||
      typeof data._text === "string")) {
    bytes = __blob_bytes(data);
  }
  if (!bytes) {
    var err2 = new Error("WebSocket.send: tipo não suportado");
    err2.name = "TypeError";
    throw err2;
  }
  this.bufferedAmount += bytes.length;
  __ws_requests.push({ op: "sendBinary", id: this._id, dataBase64: __ws_b64(bytes) });
};
WebSocket.prototype.close = function (code, reason) {
  if (code !== undefined && code !== 1000 && (code < 3000 || code > 4999)) {
    var err = new Error("WebSocket.close: código inválido " + code);
    err.name = "InvalidAccessError";
    throw err;
  }
  if (this.readyState === 2 || this.readyState === 3) return;
  this.readyState = 2;
  __ws_requests.push({ op: "close", id: this._id,
    code: code === undefined ? 1000 : code,
    reason: reason === undefined ? "" : String(reason) });
};
function __ws_set_buffered(id, amount) {
  var sock = __ws_sockets[id];
  if (sock) sock.bufferedAmount = amount;
}
function __ws_dispatch(raw) {
  var msg;
  try { msg = JSON.parse(raw); } catch (e) { return; }
  var sock = __ws_sockets[msg.id];
  if (!sock) return;
  if (typeof msg.bufferedAmount === "number") {
    sock.bufferedAmount = msg.bufferedAmount;
  }
  if (msg.type === "open") {
    sock.readyState = 1;
    sock.protocol = msg.protocol || "";
    __ws_fire(sock, "open", {});
  } else if (msg.type === "message") {
    var data;
    if (typeof msg.dataBase64 === "string") {
      var bin = atob(msg.dataBase64);
      if (sock.binaryType === "arraybuffer") {
        var bytes = new Uint8Array(bin.length);
        for (var i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
        data = bytes.buffer;
      } else {
        data = new Blob([bin]);
      }
    } else {
      data = msg.data || "";
    }
    __ws_fire(sock, "message", { data: data, origin: location.origin || "" });
  } else if (msg.type === "error") {
    __ws_fire(sock, "error", { message: msg.message || "" });
  } else if (msg.type === "close") {
    sock.readyState = 3;
    delete __ws_sockets[msg.id];
    __ws_fire(sock, "close", { code: msg.code || 1006,
      reason: msg.reason || "", wasClean: !!msg.wasClean });
  }
}
window.WebSocket = WebSocket;

var __sse_requests = [];
var __sse_sources = {};
var __sse_seq = 1;
function __sse_take() {
  var out = JSON.stringify(__sse_requests);
  __sse_requests = [];
  return out;
}
function EventSource(url, init) {
  var withCredentials = !!(init && init.withCredentials);
  var resolved = __ws_resolve_url(url, "https");
  if (resolved.indexOf("https://") !== 0) {
    var err2 = new Error("EventSource: só https:// neste cliente mini app");
    err2.name = "SyntaxError";
    throw err2;
  }
  this._id = __sse_seq++;
  this.url = resolved;
  this.readyState = 0;
  this.withCredentials = withCredentials;
  this.onopen = null;
  this.onmessage = null;
  this.onerror = null;
  this._listeners = {};
  __sse_sources[this._id] = this;
  __sse_requests.push({ op: "open", id: this._id, url: resolved,
    withCredentials: withCredentials });
}
EventSource.CONNECTING = 0;
EventSource.OPEN = 1;
EventSource.CLOSED = 2;
EventSource.prototype.CONNECTING = 0;
EventSource.prototype.OPEN = 1;
EventSource.prototype.CLOSED = 2;
EventSource.prototype.addEventListener = function (type, fn) {
  (this._listeners[type] = this._listeners[type] || []).push(fn);
};
EventSource.prototype.removeEventListener = function (type, fn) {
  this._listeners[type] = (this._listeners[type] || [])
    .filter(function (f) { return f !== fn; });
};
EventSource.prototype.close = function () {
  if (this.readyState === 2) return;
  this.readyState = 2;
  delete __sse_sources[this._id];
  __sse_requests.push({ op: "close", id: this._id });
};
function __sse_dispatch(raw) {
  var msg;
  try { msg = JSON.parse(raw); } catch (e) { return; }
  var source = __sse_sources[msg.id];
  if (!source) return;
  if (msg.type === "open") {
    source.readyState = 1;
    __ws_fire(source, "open", {});
  } else if (msg.type === "message") {
    __ws_fire(source, msg.eventType || "message", {
      data: msg.data || "", lastEventId: msg.lastEventId || "",
      origin: location.origin || "" });
  } else if (msg.type === "error") {
    if (msg.willReconnect) source.readyState = 0;
    __ws_fire(source, "error", { message: msg.message || "" });
  } else if (msg.type === "closed") {
    source.readyState = 2;
    delete __sse_sources[msg.id];
  }
}
window.EventSource = EventSource;
// Worker é instalado pelo Rust (worker.rs, install_worker_globals)
// antes dos scripts da página; sem stub aqui.

// ---- observers ---------------------------------------------------------------
function MutationObserver(callback) {
  this._callback = callback;
  this._targets = [];
  __dom_mutation_observers.push(this);
}
MutationObserver.prototype.observe = function (target) { this._targets.push(target); };
MutationObserver.prototype.disconnect = function () { this._targets = []; };
MutationObserver.prototype.takeRecords = function () { return []; };
var __dom_mutation_observers = [];
window.MutationObserver = MutationObserver;

function IntersectionObserver(callback) {
  this._callback = callback;
}
IntersectionObserver.prototype.observe = function (target) {
  var self = this;
  queueMicrotask(function () {
    self._callback([{
      target: target, isIntersecting: true, intersectionRatio: 1,
      boundingClientRect: target.getBoundingClientRect
        ? target.getBoundingClientRect() : { x: 0, y: 0, width: 0, height: 0 }
    }], self);
  });
};
IntersectionObserver.prototype.unobserve = function () {};
IntersectionObserver.prototype.disconnect = function () {};
window.IntersectionObserver = IntersectionObserver;

function ResizeObserver(callback) {
  this._callback = callback;
}
ResizeObserver.prototype.observe = function (target) {
  var self = this;
  queueMicrotask(function () {
    var rect = target.getBoundingClientRect
      ? target.getBoundingClientRect() : { width: 0, height: 0 };
    self._callback([{
      target: target,
      contentRect: { width: rect.width, height: rect.height, x: 0, y: 0 }
    }], self);
  });
};
ResizeObserver.prototype.unobserve = function () {};
ResizeObserver.prototype.disconnect = function () {};
window.ResizeObserver = ResizeObserver;

// ---- elementos: dataset, rect, remove, canvas, img ---------------------------
function __dom_enhance_el(el, data) {
  el._attrs = el._attrs || {};
  if (data) {
    if (data.width) el._attrs.width = data.width;
    if (data.height) el._attrs.height = data.height;
  }
  el.dataset = {};
  el.children = [];
  el.parentElement = null;
  el.remove = function () {
    __dom_record({ kind: "remove", node: el._node, value: "" });
  };
  el.append = function (child) { el.appendChild(child); };
  el.prepend = function (child) { el.appendChild(child); };
  el.insertBefore = function (child) { el.appendChild(child); return child; };
  el.replaceChildren = function () {
    for (var i = 0; i < arguments.length; i++) el.appendChild(arguments[i]);
  };
  el.cloneNode = function () {
    var copy = __dom_make_el({
      node: __dom_next_temp(), tag: el.tagName.toLowerCase(),
      classes: el._classes.slice(), text: el._text
    });
    copy.id = el.id;
    return copy;
  };
  el.matches = function (sel) { return __dom_matches(el, sel); };
  el.closest = function (sel) { return __dom_matches(el, sel) ? el : null; };
  el.querySelector = function (sel) { return document.querySelector(sel); };
  el.querySelectorAll = function (sel) { return document.querySelectorAll(sel); };
  el.getBoundingClientRect = function () {
    var r = __dom_rects[el._node];
    if (!r) return { x: 0, y: 0, left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 };
    return { x: r[0], y: r[1], left: r[0], top: r[1],
             right: r[0] + r[2], bottom: r[1] + r[3], width: r[2], height: r[3] };
  };
  Object.defineProperty(el, "offsetWidth", {
    get: function () { var r = __dom_rects[el._node]; return r ? r[2] : (el.width || 0); }
  });
  Object.defineProperty(el, "offsetHeight", {
    get: function () { var r = __dom_rects[el._node]; return r ? r[3] : (el.height || 0); }
  });
  Object.defineProperty(el, "clientWidth", {
    get: function () { return el.offsetWidth; }
  });
  Object.defineProperty(el, "clientHeight", {
    get: function () { return el.offsetHeight; }
  });
  el.scrollIntoView = function () {};
  el.dispatchEvent = function (event) {
    event.target = el;
    event.currentTarget = el;
    var list = (el._listeners[event.type] || []).slice();
    list.forEach(function (fn) { fn.call(el, event); });
    if (event.type === "click" && typeof el.onclick === "function") el.onclick.call(el, event);
    return !event.defaultPrevented;
  };
  var baseSetAttribute = el.setAttribute;
  el.setAttribute = function (name, v) {
    el._attrs[name] = String(v);
    baseSetAttribute(name, v);
    if (el.tagName === "CANVAS" && (name === "width" || name === "height")) {
      el[name] = parseInt(v, 10) || 0;
      if (el._ctx) el._ctx._reset();
    }
    if (el.tagName === "IMG" && name === "src") el.src = String(v);
    if (el.tagName === "VIDEO" && (name === "src" || name === "poster")) {
      el[name] = String(v);
    }
    if (el.tagName === "VIDEO" &&
        (name === "loop" || name === "muted" || name === "controls" ||
         name === "autoplay" || name === "playsinline")) {
      el[name === "playsinline" ? "playsInline" : name] = true;
    }
  };
  if (el.tagName === "CANVAS") {
    el.width = parseInt((data && data.width) || el._attrs.width || "300", 10) || 300;
    el.height = parseInt((data && data.height) || el._attrs.height || "150", 10) || 150;
    el.getContext = function (kind) {
      if (kind === "webgl" || kind === "experimental-webgl" ||
          kind === "webgl2") {
        if (typeof __webgl_make_ctx !== "function") return null;
        if (el._ctx) return null; // canvas já é 2D (spec: um modo só)
        return __webgl_make_ctx(el, kind === "webgl2" ? 2 : 1);
      }
      if (kind !== "2d") return null;
      if (el._glctx) return null; // canvas já é WebGL
      if (!el._ctx) el._ctx = __canvas_make_ctx(el);
      return el._ctx;
    };
    el.toDataURL = function () {
      throw new Error("canvas.toDataURL não suportado neste cliente");
    };
    el.toBlob = function (cb) { if (cb) cb(null); };
  }
  if (el.tagName === "AUDIO" && typeof __audio_enhance === "function" &&
      !el._mediaNode) {
    __audio_enhance(el);
  }
  if (el.tagName === "VIDEO") {
    // Decoder MP4/H.264 puro no motor (video.rs): o shim real
    // (__video_enhance) é injetado depois do DOM; p/
    // createElement("video") ele já existe. Antes disso (HTML
    // inicial) o motor chama __video_enhance logo após injetar.
    if (typeof __video_enhance === "function") {
      __video_enhance(el);
    } else {
      el.videoWidth = 0;
      el.videoHeight = 0;
      el.currentTime = 0;
      el.duration = NaN;
      el.paused = true;
      el.readyState = 0;
      el.play = function () {
        var err = new Error("vídeo ainda carregando neste cliente");
        err.name = "NotSupportedError";
        return Promise.reject(err);
      };
      el.pause = function () { el.paused = true; };
    }
  }
  if (el.tagName === "IMG") {
    el.naturalWidth = 0;
    el.naturalHeight = 0;
    el.complete = false;
    var currentSrc = el.src || "";
    Object.defineProperty(el, "src", {
      get: function () { return currentSrc; },
      set: function (v) {
        currentSrc = String(v);
        el._attrs.src = currentSrc;
        if (currentSrc) {
          __dom_record({ kind: "imgSrc", node: el._node, value: currentSrc });
        }
      }
    });
    if (currentSrc && el._node < 0) {
      __dom_record({ kind: "imgSrc", node: el._node, value: currentSrc });
    }
  }
  return el;
}
var __dom_make_el_base = __dom_make_el;
__dom_make_el = function (data) {
  return __dom_enhance_el(__dom_make_el_base(data), data);
};
__dom_all().forEach(function (el) {
  var data = null;
  for (var i = 0; i < __dom_snapshot.length; i++) {
    if (__dom_snapshot[i].node === el._node) { data = __dom_snapshot[i]; break; }
  }
  __dom_enhance_el(el, data);
});
function __dom_img_loaded(tempId, ok) {
  var el = __dom_elements[tempId];
  if (!el) return;
  el.complete = true;
  var event = { type: ok ? "load" : "error", target: el };
  var list = (el._listeners[event.type] || []).slice();
  list.forEach(function (fn) { try { fn.call(el, event); } catch (e) {} });
  var handler = ok ? el.onload : el.onerror;
  if (typeof handler === "function") {
    try { handler.call(el, event); } catch (e) {}
  }
}
function Image(width, height) {
  var el = document.createElement("img");
  if (width) el.width = width;
  if (height) el.height = height;
  return el;
}
window.Image = Image;

// ---- Canvas 2D ----------------------------------------------------------------
function __canvas_gradient(kind, params) {
  return {
    _kind: kind, _params: params, _stops: [],
    addColorStop: function (offset, color) {
      this._stops.push([Math.max(0, Math.min(1, offset)), String(color)]);
    },
    _serialize: function (transformPoint) {
      var out = { kind: kind, stops: this._stops };
      var p = this._params;
      if (kind === "linear") {
        var a = transformPoint(p[0], p[1]), b = transformPoint(p[2], p[3]);
        out.x0 = a[0]; out.y0 = a[1]; out.x1 = b[0]; out.y1 = b[1];
      } else if (kind === "radial") {
        var c = transformPoint(p[0], p[1]), d = transformPoint(p[3], p[4]);
        out.x0 = c[0]; out.y0 = c[1]; out.r0 = p[2];
        out.x1 = d[0]; out.y1 = d[1]; out.r1 = p[5];
      } else if (kind === "conic") {
        var e = transformPoint(p[1], p[2]);
        out.startAngle = p[0]; out.x = e[0]; out.y = e[1];
      }
      return out;
    }
  };
}
function Path2D(path) {
  this._subpaths = path && path._subpaths
    ? JSON.parse(JSON.stringify(path._subpaths)) : [];
  this._current = null;
}
Path2D.prototype.moveTo = function (x, y) {
  this._current = { pts: [[x, y]], closed: false };
  this._subpaths.push(this._current);
};
Path2D.prototype.lineTo = function (x, y) {
  if (!this._current) this.moveTo(x, y);
  else this._current.pts.push([x, y]);
};
Path2D.prototype.closePath = function () {
  if (this._current) this._current.closed = true;
};
Path2D.prototype.rect = function (x, y, w, h) {
  this._subpaths.push({ pts: [[x, y], [x + w, y], [x + w, y + h], [x, y + h]], closed: true });
  this._current = null;
};
Path2D.prototype.arc = function (x, y, r, start, end, ccw) {
  __canvas_arc(this, x, y, r, r, 0, start, end, ccw);
};
Path2D.prototype.ellipse = function (x, y, rx, ry, rotation, start, end, ccw) {
  __canvas_arc(this, x, y, rx, ry, rotation, start, end, ccw);
};
function __canvas_arc(path, x, y, rx, ry, rotation, start, end, ccw) {
  var sweep = end - start;
  if (!ccw && sweep < 0) sweep += Math.PI * 2;
  if (ccw && sweep > 0) sweep -= Math.PI * 2;
  if (Math.abs(sweep) >= Math.PI * 2) sweep = ccw ? -Math.PI * 2 : Math.PI * 2;
  var steps = Math.max(8, Math.min(128, Math.ceil(Math.abs(sweep) * Math.max(rx, ry) / 4)));
  for (var i = 0; i <= steps; i++) {
    var angle = start + sweep * (i / steps);
    var px = Math.cos(angle) * rx, py = Math.sin(angle) * ry;
    var cos = Math.cos(rotation || 0), sin = Math.sin(rotation || 0);
    var point = [x + px * cos - py * sin, y + px * sin + py * cos];
    if (i === 0 && !path._current) path.moveTo(point[0], point[1]);
    else path.lineTo(point[0], point[1]);
  }
}
window.Path2D = Path2D;

function __canvas_make_ctx(canvas) {
  var ctx = {
    canvas: canvas,
    fillStyle: "#000000", strokeStyle: "#000000",
    lineWidth: 1, lineCap: "butt", lineJoin: "miter", miterLimit: 10,
    lineDashOffset: 0, globalAlpha: 1, globalCompositeOperation: "source-over",
    font: "10px sans-serif", textAlign: "start", textBaseline: "alphabetic",
    shadowColor: "rgba(0, 0, 0, 0)", shadowBlur: 0, shadowOffsetX: 0, shadowOffsetY: 0,
    imageSmoothingEnabled: true,
    _ops: [], _dirty: false, _dash: [],
    _matrix: [1, 0, 0, 1, 0, 0], _stack: [], _clips: [],
    _path: new Path2D()
  };
  ctx._reset = function () {
    ctx._ops = [];
    ctx._dirty = true;
    ctx._matrix = [1, 0, 0, 1, 0, 0];
    ctx._clips = [];
    ctx._path = new Path2D();
  };
  function transformPoint(x, y) {
    var m = ctx._matrix;
    return [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]];
  }
  ctx._transformPoint = transformPoint;
  function transformPolys(subpaths) {
    return subpaths.map(function (sub) {
      return sub.pts.map(function (pt) { return transformPoint(pt[0], pt[1]); });
    });
  }
  function paintOf(style) {
    if (style && typeof style === "object" && style._serialize) {
      return style._serialize(transformPoint);
    }
    if (style && typeof style === "object" && style._pattern) {
      return { kind: "pattern", scene: style._pattern };
    }
    return { kind: "solid", color: String(style) };
  }
  function shadowOf() {
    if (!ctx.shadowColor || ctx.shadowColor === "transparent" ||
        /rgba\([^)]*,\s*0\)$/.test(ctx.shadowColor)) return null;
    if (!ctx.shadowBlur && !ctx.shadowOffsetX && !ctx.shadowOffsetY) return null;
    return { color: String(ctx.shadowColor), blur: ctx.shadowBlur,
             dx: ctx.shadowOffsetX, dy: ctx.shadowOffsetY };
  }
  function push(op) {
    if (ctx._ops.length < 5000) ctx._ops.push(op);
    ctx._dirty = true;
  }
  ctx.save = function () {
    ctx._stack.push({
      fillStyle: ctx.fillStyle, strokeStyle: ctx.strokeStyle,
      lineWidth: ctx.lineWidth, lineCap: ctx.lineCap, lineJoin: ctx.lineJoin,
      miterLimit: ctx.miterLimit, lineDashOffset: ctx.lineDashOffset,
      globalAlpha: ctx.globalAlpha,
      globalCompositeOperation: ctx.globalCompositeOperation,
      font: ctx.font, textAlign: ctx.textAlign, textBaseline: ctx.textBaseline,
      shadowColor: ctx.shadowColor, shadowBlur: ctx.shadowBlur,
      shadowOffsetX: ctx.shadowOffsetX, shadowOffsetY: ctx.shadowOffsetY,
      dash: ctx._dash.slice(), matrix: ctx._matrix.slice(),
      clips: JSON.parse(JSON.stringify(ctx._clips))
    });
  };
  ctx.restore = function () {
    var state = ctx._stack.pop();
    if (!state) return;
    Object.keys(state).forEach(function (key) {
      if (key === "matrix") ctx._matrix = state.matrix;
      else if (key === "clips") ctx._clips = state.clips;
      else if (key === "dash") ctx._dash = state.dash;
      else ctx[key] = state[key];
    });
  };
  ctx.translate = function (x, y) {
    ctx._matrix = __matrix_multiply(ctx._matrix, [1, 0, 0, 1, x, y]);
  };
  ctx.scale = function (x, y) {
    ctx._matrix = __matrix_multiply(ctx._matrix, [x, 0, 0, y, 0, 0]);
  };
  ctx.rotate = function (angle) {
    var cos = Math.cos(angle), sin = Math.sin(angle);
    ctx._matrix = __matrix_multiply(ctx._matrix, [cos, sin, -sin, cos, 0, 0]);
  };
  ctx.transform = function (a, b, c, d, e, f) {
    ctx._matrix = __matrix_multiply(ctx._matrix, [a, b, c, d, e, f]);
  };
  ctx.setTransform = function (a, b, c, d, e, f) {
    if (a && typeof a === "object") {
      ctx._matrix = [a.a, a.b, a.c, a.d, a.e, a.f];
    } else {
      ctx._matrix = [a, b, c, d, e, f];
    }
  };
  ctx.resetTransform = function () { ctx._matrix = [1, 0, 0, 1, 0, 0]; };
  ctx.getTransform = function () {
    var m = ctx._matrix;
    return { a: m[0], b: m[1], c: m[2], d: m[3], e: m[4], f: m[5] };
  };
  ctx.beginPath = function () { ctx._path = new Path2D(); };
  ctx.moveTo = function (x, y) { ctx._path.moveTo(x, y); };
  ctx.lineTo = function (x, y) { ctx._path.lineTo(x, y); };
  ctx.closePath = function () { ctx._path.closePath(); };
  ctx.rect = function (x, y, w, h) { ctx._path.rect(x, y, w, h); };
  ctx.roundRect = function (x, y, w, h, radii) {
    var r = typeof radii === "number" ? radii : (radii && radii[0]) || 0;
    r = Math.min(r, Math.abs(w) / 2, Math.abs(h) / 2);
    ctx.moveTo(x + r, y);
    ctx.lineTo(x + w - r, y);
    ctx.arc(x + w - r, y + r, r, -Math.PI / 2, 0);
    ctx.lineTo(x + w, y + h - r);
    ctx.arc(x + w - r, y + h - r, r, 0, Math.PI / 2);
    ctx.lineTo(x + r, y + h);
    ctx.arc(x + r, y + h - r, r, Math.PI / 2, Math.PI);
    ctx.lineTo(x, y + r);
    ctx.arc(x + r, y + r, r, Math.PI, Math.PI * 1.5);
    ctx.closePath();
  };
  ctx.arc = function (x, y, r, start, end, ccw) {
    ctx._path.arc(x, y, r, start, end, ccw);
  };
  ctx.ellipse = function (x, y, rx, ry, rotation, start, end, ccw) {
    ctx._path.ellipse(x, y, rx, ry, rotation, start, end, ccw);
  };
  ctx.arcTo = function (x1, y1, x2, y2) { ctx.lineTo(x1, y1); ctx.lineTo(x2, y2); };
  ctx.quadraticCurveTo = function (cpx, cpy, x, y) {
    var current = ctx._path._current;
    var start = current && current.pts.length
      ? current.pts[current.pts.length - 1] : [cpx, cpy];
    for (var i = 1; i <= 24; i++) {
      var t = i / 24, u = 1 - t;
      ctx.lineTo(
        u * u * start[0] + 2 * u * t * cpx + t * t * x,
        u * u * start[1] + 2 * u * t * cpy + t * t * y
      );
    }
  };
  ctx.bezierCurveTo = function (cp1x, cp1y, cp2x, cp2y, x, y) {
    var current = ctx._path._current;
    var start = current && current.pts.length
      ? current.pts[current.pts.length - 1] : [cp1x, cp1y];
    for (var i = 1; i <= 32; i++) {
      var t = i / 32, u = 1 - t;
      ctx.lineTo(
        u*u*u*start[0] + 3*u*u*t*cp1x + 3*u*t*t*cp2x + t*t*t*x,
        u*u*u*start[1] + 3*u*u*t*cp1y + 3*u*t*t*cp2y + t*t*t*y
      );
    }
  };
  function pathOf(arg) {
    return arg && arg._subpaths ? arg : ctx._path;
  }
  ctx.fill = function (arg) {
    var rule = typeof arg === "string" ? arg : "nonzero";
    var path = pathOf(arg);
    push({
      op: "fill", polys: transformPolys(path._subpaths),
      paint: paintOf(ctx.fillStyle), alpha: ctx.globalAlpha,
      rule: rule === "evenodd" ? "evenodd" : "nonzero",
      clips: ctx._clips, composite: ctx.globalCompositeOperation,
      shadow: shadowOf()
    });
  };
  ctx.stroke = function (arg) {
    var path = pathOf(arg);
    var scale = Math.sqrt(Math.abs(ctx._matrix[0] * ctx._matrix[3] -
                                   ctx._matrix[1] * ctx._matrix[2])) || 1;
    push({
      op: "stroke", polys: transformPolys(path._subpaths),
      closed: path._subpaths.map(function (s) { return !!s.closed; }),
      paint: paintOf(ctx.strokeStyle), alpha: ctx.globalAlpha,
      width: ctx.lineWidth * scale, cap: ctx.lineCap, join: ctx.lineJoin,
      dash: ctx._dash, dashOffset: ctx.lineDashOffset,
      clips: ctx._clips, composite: ctx.globalCompositeOperation,
      shadow: shadowOf()
    });
  };
  ctx.clip = function (arg) {
    var path = pathOf(arg);
    ctx._clips.push(transformPolys(path._subpaths));
  };
  ctx.fillRect = function (x, y, w, h) {
    var path = new Path2D();
    path.rect(x, y, w, h);
    push({
      op: "fill", polys: transformPolys(path._subpaths),
      paint: paintOf(ctx.fillStyle), alpha: ctx.globalAlpha, rule: "nonzero",
      clips: ctx._clips, composite: ctx.globalCompositeOperation, shadow: shadowOf()
    });
  };
  ctx.strokeRect = function (x, y, w, h) {
    var saved = ctx._path;
    ctx._path = new Path2D();
    ctx._path.rect(x, y, w, h);
    ctx.stroke();
    ctx._path = saved;
  };
  ctx.clearRect = function (x, y, w, h) {
    var corners = [
      transformPoint(x, y), transformPoint(x + w, y),
      transformPoint(x + w, y + h), transformPoint(x, y + h)
    ];
    push({ op: "clear", poly: corners, clips: ctx._clips });
  };
  ctx.createLinearGradient = function (x0, y0, x1, y1) {
    return __canvas_gradient("linear", [x0, y0, x1, y1]);
  };
  ctx.createRadialGradient = function (x0, y0, r0, x1, y1, r1) {
    return __canvas_gradient("radial", [x0, y0, r0, x1, y1, r1]);
  };
  ctx.createConicGradient = function (startAngle, x, y) {
    return __canvas_gradient("conic", [startAngle, x, y]);
  };
  ctx.createPattern = function (source) {
    if (source && source.tagName === "CANVAS" && source._ctx) {
      return { _pattern: {
        width: source.width, height: source.height, ops: source._ctx._ops
      } };
    }
    return null; // pattern de <img>: não suportado, honesto
  };
  ctx.setLineDash = function (segments) { ctx._dash = (segments || []).slice(); };
  ctx.getLineDash = function () { return ctx._dash.slice(); };
  function fontInfo() {
    var match = /(\d+(?:\.\d+)?)px/.exec(ctx.font || "");
    return {
      size: match ? parseFloat(match[1]) : 10,
      bold: /bold|[6-9]00/.test(ctx.font || ""),
      italic: /italic|oblique/.test(ctx.font || "")
    };
  }
  ctx.measureText = function (text) {
    var info = fontInfo();
    var width = String(text).length * info.size * (info.bold ? 0.6 : 0.55);
    return { width: width, actualBoundingBoxAscent: info.size * 0.8,
             actualBoundingBoxDescent: info.size * 0.2 };
  };
  function textOp(text, x, y, stroke, maxWidth) {
    var info = fontInfo();
    var point = transformPoint(x, y);
    var scaleY = Math.sqrt(ctx._matrix[1] * ctx._matrix[1] +
                           ctx._matrix[3] * ctx._matrix[3]) || 1;
    push({
      op: "text", x: point[0], y: point[1], text: String(text),
      size: info.size * scaleY, bold: info.bold, italic: info.italic,
      paint: paintOf(stroke ? ctx.strokeStyle : ctx.fillStyle),
      alpha: ctx.globalAlpha, align: ctx.textAlign, baseline: ctx.textBaseline,
      strokeWidth: stroke ? ctx.lineWidth : 0,
      maxWidth: maxWidth || null,
      angle: Math.atan2(ctx._matrix[1], ctx._matrix[0])
    });
  }
  ctx.fillText = function (text, x, y, maxWidth) { textOp(text, x, y, false, maxWidth); };
  ctx.strokeText = function (text, x, y, maxWidth) { textOp(text, x, y, true, maxWidth); };
  ctx.drawImage = function (source, dx, dy, dw, dh, sx, sy, sw, sh) {
    if (!source) return;
    // <video> sem frame decodificado: InvalidStateError (spec).
    if (source.tagName === "VIDEO" && (source.readyState || 0) < 2) {
      var err = new Error("drawImage(video) sem frame (readyState < 2)");
      err.name = "InvalidStateError";
      throw err;
    }
    var sourceW = source.naturalWidth || source.videoWidth ||
      source.width || dw || 0;
    var sourceH = source.naturalHeight || source.videoHeight ||
      source.height || dh || 0;
    var destX = dx, destY = dy, destW = dw, destH = dh;
    var srcRect = null;
    if (arguments.length === 3) { destW = sourceW; destH = sourceH; }
    if (arguments.length === 9) {
      // drawImage(img, sx, sy, sw, sh, dx, dy, dw, dh)
      srcRect = [dx, dy, dw, dh];
      destX = sx; destY = sy; destW = sw; destH = sh;
    }
    if (!destW || !destH) return;
    var origin = transformPoint(destX, destY);
    var cornerX = transformPoint(destX + destW, destY);
    var cornerY = transformPoint(destX, destY + destH);
    var axisX = [cornerX[0] - origin[0], cornerX[1] - origin[1]];
    var axisY = [cornerY[0] - origin[0], cornerY[1] - origin[1]];
    if (source.tagName === "CANVAS" && source._ctx) {
      push({
        op: "imageScene",
        scene: { width: source.width, height: source.height, ops: source._ctx._ops },
        origin: origin, axisX: axisX, axisY: axisY,
        alpha: ctx.globalAlpha, clips: ctx._clips,
        composite: ctx.globalCompositeOperation
      });
    } else if (typeof source._node === "number") {
      push({
        op: "image", node: source._node, origin: origin,
        axisX: axisX, axisY: axisY, alpha: ctx.globalAlpha,
        src: srcRect, srcW: sourceW, srcH: sourceH,
        kind: source.tagName === "VIDEO" ? "video" : "img"
      });
    }
  };
  ctx.createImageData = function (w, h) {
    if (typeof w === "object") { h = w.height; w = w.width; }
    return { width: w, height: h, data: new Uint8ClampedArray(w * h * 4) };
  };
  ctx.putImageData = function (imageData, x, y) {
    push({
      op: "pixels", x: x, y: y, width: imageData.width, height: imageData.height,
      data: Array.prototype.slice.call(imageData.data)
    });
  };
  ctx.getImageData = function () {
    throw new Error("canvas.getImageData não suportado neste cliente");
  };
  ctx.isPointInPath = function () { return false; };
  ctx.isPointInStroke = function () { return false; };
  return ctx;
}
function __matrix_multiply(m, n) {
  return [
    m[0] * n[0] + m[2] * n[1],
    m[1] * n[0] + m[3] * n[1],
    m[0] * n[2] + m[2] * n[3],
    m[1] * n[2] + m[3] * n[3],
    m[0] * n[4] + m[2] * n[5] + m[4],
    m[1] * n[4] + m[3] * n[5] + m[5]
  ];
}
// Cena do canvas entra nas mutações quando suja (snapshot completo).
var __dom_take_mutations_base = __dom_take_mutations;
__dom_take_mutations = function () {
  if (typeof __audio_flush === "function") __audio_flush();
  if (typeof __webgl_flush_all === "function") __webgl_flush_all();
  __dom_all().forEach(function (el) {
    if (el.tagName === "CANVAS" && el._ctx && el._ctx._dirty) {
      el._ctx._dirty = false;
      var scene = JSON.stringify({
        width: el.width, height: el.height, ops: el._ctx._ops
      });
      if (scene.length < 2 * 1024 * 1024) {
        __dom_mutations.push({ kind: "canvas", node: el._node, value: scene });
      }
    }
  });
  var mutations = __dom_mutations.slice();
  var out = __dom_take_mutations_base();
  if (mutations.length && __dom_mutation_observers.length) {
    __dom_mutation_observers.forEach(function (observer) {
      if (!observer._targets.length) return;
      var records = mutations.map(function (m) {
        return { type: "attributes", target: __dom_elements[m.node] || document.body };
      });
      queueMicrotask(function () {
        try { observer._callback(records, observer); } catch (e) {}
      });
    });
  }
  return out;
};

// ---- fetch / XHR ---------------------------------------------------------------
var __net_requests = [];
var __net_pending = {};
var __net_seq = 1;
function __net_take() {
  var out = JSON.stringify(__net_requests);
  __net_requests = [];
  return out;
}
function Headers(init) {
  this._map = {};
  if (init) {
    if (init instanceof Headers) {
      var self = this;
      init.forEach(function (v, k) { self.set(k, v); });
    } else if (Array.isArray(init)) {
      var self2 = this;
      init.forEach(function (pair) { self2.set(pair[0], pair[1]); });
    } else {
      var self3 = this;
      Object.keys(init).forEach(function (k) { self3.set(k, init[k]); });
    }
  }
}
Headers.prototype.set = function (name, value) {
  this._map[String(name).toLowerCase()] = String(value);
};
Headers.prototype.append = function (name, value) {
  var key = String(name).toLowerCase();
  this._map[key] = this._map[key] ? this._map[key] + ", " + value : String(value);
};
Headers.prototype.get = function (name) {
  var value = this._map[String(name).toLowerCase()];
  return value === undefined ? null : value;
};
Headers.prototype.has = function (name) {
  return String(name).toLowerCase() in this._map;
};
Headers.prototype.delete = function (name) {
  delete this._map[String(name).toLowerCase()];
};
Headers.prototype.forEach = function (fn) {
  var self = this;
  Object.keys(this._map).forEach(function (k) { fn(self._map[k], k); });
};
window.Headers = Headers;

// Blob/File byte-exatos: quem instalou antes (IndexedDB, com
// _bytes) prevalece — aqui NÃO sobrescrevemos. Só definimos o
// fallback (também com _bytes) se o contexto ainda não tiver.
function __blob_bytes(value) {
  if (!value || typeof value !== "object") return new Uint8Array(0);
  if (value._bytes instanceof Uint8Array) return value._bytes;
  if (typeof value._text === "string") {
    return new TextEncoder().encode(value._text);
  }
  return new Uint8Array(0);
}
function __is_blob_like(value) {
  return !!value && typeof value === "object" &&
    (value._bytes instanceof Uint8Array || typeof value._text === "string") &&
    typeof value.size === "number" && typeof value.type === "string";
}
if (typeof globalThis.Blob !== "function") {
  var Blob = function (parts, options) {
    var chunks = (parts || []).map(function (part) {
      if (typeof part === "string") return new TextEncoder().encode(part);
      if (part instanceof ArrayBuffer) return new Uint8Array(part);
      if (ArrayBuffer.isView(part)) {
        return new Uint8Array(part.buffer, part.byteOffset, part.byteLength);
      }
      if (__is_blob_like(part)) return __blob_bytes(part);
      return new TextEncoder().encode(String(part));
    });
    var total = 0;
    chunks.forEach(function (c) { total += c.length; });
    var bytes = new Uint8Array(total);
    var offset = 0;
    chunks.forEach(function (c) { bytes.set(c, offset); offset += c.length; });
    this._bytes = bytes;
    this._text = new TextDecoder().decode(bytes);
    this.type = String((options && options.type) || "").toLowerCase();
    this.size = total;
  };
  Blob.prototype.text = function () {
    return Promise.resolve(new TextDecoder().decode(this._bytes));
  };
  Blob.prototype.arrayBuffer = function () {
    return Promise.resolve(this._bytes.slice().buffer);
  };
  Blob.prototype.slice = function (start, end, type) {
    var size = this.size;
    var from = start === undefined ? 0
      : start < 0 ? Math.max(size + start, 0) : Math.min(start, size);
    var to = end === undefined ? size
      : end < 0 ? Math.max(size + end, 0) : Math.min(end, size);
    return new Blob([this._bytes.subarray(from, Math.max(from, to))],
      { type: type || "" });
  };
  globalThis.Blob = Blob;
}
if (typeof globalThis.File !== "function") {
  var File = function (parts, name, options) {
    globalThis.Blob.call(this, parts, options);
    this.name = String(name === undefined ? "" : name);
    this.lastModified = (options && options.lastModified) || Date.now();
    this.webkitRelativePath = "";
  };
  File.prototype = Object.create(globalThis.Blob.prototype);
  File.prototype.constructor = File;
  globalThis.File = File;
}
// Registro de Blob URLs compartilhado (Worker/AudioWorklet/fetch
// blob: resolvem pelo mesmo mapa; guarda o objeto com _bytes).
var __tg_blob_urls = globalThis.__tg_blob_urls ||
  (globalThis.__tg_blob_urls = {});
if (!URL.createObjectURL || !URL.createObjectURL.__tgBlobUrls) {
  URL.createObjectURL = function (blob) {
    if (!__is_blob_like(blob)) {
      throw new TypeError("createObjectURL: esperado Blob/File");
    }
    var seq = globalThis.__tg_blob_seq || 1;
    globalThis.__tg_blob_seq = seq + 1;
    var url = "blob:tgmini/" + seq;
    __tg_blob_urls[url] = blob;
    return url;
  };
  URL.createObjectURL.__tgBlobUrls = true;
}
if (!URL.revokeObjectURL || !URL.revokeObjectURL.__tgBlobUrls) {
  URL.revokeObjectURL = function (url) { delete __tg_blob_urls[String(url)]; };
  URL.revokeObjectURL.__tgBlobUrls = true;
}
function __blob_url_text(url) {
  var blob = __tg_blob_urls[String(url)];
  return blob ? new TextDecoder().decode(__blob_bytes(blob)) : null;
}
// structuredClone de Blob/File binário: marker byte-exato do
// IndexedDB em volta do codec nativo (que só lê _text).
if (typeof globalThis.structuredClone === "function" &&
    globalThis.__tg_idb_blob_hooks &&
    !globalThis.structuredClone.__tgBlobWrap) {
  var __structured_clone_native = globalThis.structuredClone;
  var __structured_clone_wrap = function (value, options) {
    var hooks = globalThis.__tg_idb_blob_hooks;
    var prepared = hooks.prepare(value);
    var cloned = __structured_clone_native(prepared, options);
    return hooks.restore(cloned);
  };
  __structured_clone_wrap.__tgBlobWrap = true;
  globalThis.structuredClone = __structured_clone_wrap;
}

function FormData() {
  this._entries = [];
}
FormData.prototype.append = function (name, value, filename) {
  if (__is_blob_like(value)) {
    this._entries.push([String(name), value,
      filename !== undefined ? String(filename)
        : (typeof value.name === "string" ? value.name : "blob")]);
  } else {
    this._entries.push([String(name), String(value)]);
  }
};
FormData.prototype.set = function (name, value) {
  this.delete(name);
  this.append(name, value);
};
FormData.prototype.get = function (name) {
  for (var i = 0; i < this._entries.length; i++) {
    if (this._entries[i][0] === name) return this._entries[i][1];
  }
  return null;
};
FormData.prototype.getAll = function (name) {
  return this._entries.filter(function (e) { return e[0] === name; })
    .map(function (e) { return e[1]; });
};
FormData.prototype.has = function (name) { return this.get(name) !== null; };
FormData.prototype.delete = function (name) {
  this._entries = this._entries.filter(function (e) { return e[0] !== name; });
};
FormData.prototype.forEach = function (fn) {
  this._entries.forEach(function (e) { fn(e[1], e[0]); });
};
window.FormData = FormData;

function AbortSignal() {
  this.aborted = false;
  this._listeners = [];
}
AbortSignal.prototype.addEventListener = function (type, fn) {
  if (type === "abort") this._listeners.push(fn);
};
AbortSignal.prototype.removeEventListener = function (type, fn) {
  this._listeners = this._listeners.filter(function (f) { return f !== fn; });
};
function AbortController() {
  this.signal = new AbortSignal();
}
AbortController.prototype.abort = function () {
  if (this.signal.aborted) return;
  this.signal.aborted = true;
  this.signal._listeners.slice().forEach(function (fn) {
    try { fn({ type: "abort" }); } catch (e) {}
  });
};
window.AbortController = AbortController;
window.AbortSignal = AbortSignal;

function __net_body(body, headers) {
  if (body === null || body === undefined) return null;
  if (typeof body === "string") return { body: body };
  if (body instanceof URLSearchParams) {
    if (!headers.has("content-type")) {
      headers.set("content-type", "application/x-www-form-urlencoded;charset=UTF-8");
    }
    return { body: body.toString() };
  }
  if (body instanceof FormData) {
    var boundary = "----telegram-rust-" + Math.random().toString(36).slice(2);
    headers.set("content-type", "multipart/form-data; boundary=" + boundary);
    var chunks = [];
    body._entries.forEach(function (entry) {
      var head = "--" + boundary + "\r\n" +
        "Content-Disposition: form-data; name=\"" + entry[0] + "\"";
      if (__is_blob_like(entry[1])) {
        head += "; filename=\"" + (entry[2] || "blob") + "\"\r\n" +
          "Content-Type: " + (entry[1].type || "application/octet-stream") +
          "\r\n\r\n";
        chunks.push(new TextEncoder().encode(head));
        chunks.push(__blob_bytes(entry[1]));
        chunks.push(new TextEncoder().encode("\r\n"));
      } else {
        chunks.push(new TextEncoder().encode(
          head + "\r\n\r\n" + entry[1] + "\r\n"));
      }
    });
    chunks.push(new TextEncoder().encode("--" + boundary + "--\r\n"));
    var total = 0;
    chunks.forEach(function (c) { total += c.length; });
    var bytes = new Uint8Array(total);
    var offset = 0;
    chunks.forEach(function (c) { bytes.set(c, offset); offset += c.length; });
    return { bodyBase64: __ws_b64(bytes) };
  }
  if (__is_blob_like(body)) {
    if (body.type && !headers.has("content-type")) headers.set("content-type", body.type);
    return { bodyBase64: __ws_b64(__blob_bytes(body)) };
  }
  if (body instanceof ArrayBuffer || ArrayBuffer.isView(body)) {
    var bytes = body instanceof ArrayBuffer
      ? new Uint8Array(body)
      : new Uint8Array(body.buffer, body.byteOffset, body.byteLength);
    var binary = "";
    for (var i = 0; i < bytes.length; i++) binary += String.fromCharCode(bytes[i]);
    return { bodyBase64: btoa(binary) };
  }
  return { body: String(body) };
}
function __net_enqueue(request, pending) {
  var id = __net_seq++;
  __net_pending[id] = pending;
  request.id = id;
  __net_requests.push(request);
  return id;
}
function __net_response(payload) {
  var headers = new Headers();
  (payload.headers || []).forEach(function (pair) { headers.append(pair[0], pair[1]); });
  var binary = payload.bodyBase64 ? atob(payload.bodyBase64) : "";
  var bytes = new Uint8Array(binary.length);
  for (var i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  var text = new TextDecoder().decode(bytes);
  var response = {
    ok: payload.status >= 200 && payload.status < 300,
    status: payload.status,
    statusText: payload.statusText || "",
    headers: headers,
    url: payload.url || "",
    redirected: false,
    type: "basic",
    bodyUsed: false,
    text: function () { return Promise.resolve(text); },
    json: function () {
      return Promise.resolve().then(function () { return JSON.parse(text); });
    },
    arrayBuffer: function () { return Promise.resolve(bytes.buffer); },
    blob: function () {
      return Promise.resolve(new Blob([bytes],
        { type: headers.get("content-type") || "" }));
    },
    clone: function () { return __net_response(payload); }
  };
  return response;
}
function Request(input, options) {
  options = options || {};
  this.url = typeof input === "string" ? input : (input && input.url) || "";
  this.method = String(options.method ||
    (input && input.method) || "GET").toUpperCase();
  this.headers = new Headers(options.headers || (input && input.headers));
  this.credentials = options.credentials ||
    (input && input.credentials) || "same-origin";
  this.body = options.body !== undefined ? options.body
    : (input && input.body !== undefined ? input.body : null);
  this.signal = options.signal || (input && input.signal) || null;
}
window.Request = Request;
function __credentials_mode(value) {
  var mode = value === undefined || value === null ? "same-origin" : String(value);
  if (mode !== "omit" && mode !== "same-origin" && mode !== "include") {
    throw new TypeError("credentials inválido: " + mode);
  }
  return mode;
}
function fetch(input, options) {
  options = options || {};
  var url = typeof input === "string" ? input : (input && input.url) || String(input);
  var method = String(options.method ||
    (input && input.method) || "GET").toUpperCase();
  var headers = new Headers(options.headers || (input && input.headers));
  var signal = options.signal || (input && input.signal) || null;
  var credentials;
  try {
    credentials = __credentials_mode(options.credentials !== undefined
      ? options.credentials : (input && input.credentials));
  } catch (e) {
    return Promise.reject(e);
  }
  // fetch de Blob URL local: resolve do registro, sem rede.
  if (String(url).indexOf("blob:tgmini/") === 0) {
    var blob = __tg_blob_urls[String(url)];
    if (!blob) return Promise.reject(new TypeError("Blob URL desconhecida"));
    var blobBytes = __blob_bytes(blob);
    return Promise.resolve(__net_response({
      status: 200, statusText: "OK",
      headers: [["content-type", blob.type || ""]],
      url: String(url), bodyBase64: __ws_b64(blobBytes)
    }));
  }
  return new Promise(function (resolve, reject) {
    if (signal && signal.aborted) {
      var err = new Error("The operation was aborted");
      err.name = "AbortError";
      reject(err);
      return;
    }
    var bodyPart = __net_body(
      options.body !== undefined ? options.body
        : (input && input.body !== undefined ? input.body : null), headers);
    var request = {
      method: method, url: url, credentials: credentials,
      headers: Object.keys(headers._map).map(function (k) { return [k, headers._map[k]]; }),
      body: bodyPart ? (bodyPart.body || null) : null,
      bodyBase64: bodyPart ? (bodyPart.bodyBase64 || null) : null
    };
    var id = __net_enqueue(request, {
      kind: "fetch", resolve: resolve, reject: reject
    });
    if (signal) {
      signal.addEventListener("abort", function () {
        delete __net_pending[id];
        var abortErr = new Error("The operation was aborted");
        abortErr.name = "AbortError";
        reject(abortErr);
      });
    }
  });
}
window.fetch = fetch;

function XMLHttpRequest() {
  this.readyState = 0;
  this.status = 0;
  this.statusText = "";
  this.responseText = "";
  this.response = null;
  this.responseType = "";
  this.responseURL = "";
  this.withCredentials = false;
  this.timeout = 0;
  this._headers = {};
  this._listeners = {};
  this._responseHeaders = {};
  this.onreadystatechange = null;
  this.onload = null;
  this.onerror = null;
  this.onloadend = null;
  this.onabort = null;
}
XMLHttpRequest.UNSENT = 0;
XMLHttpRequest.OPENED = 1;
XMLHttpRequest.HEADERS_RECEIVED = 2;
XMLHttpRequest.LOADING = 3;
XMLHttpRequest.DONE = 4;
XMLHttpRequest.prototype.open = function (method, url, async) {
  if (async === false) {
    throw new Error("XMLHttpRequest síncrono não suportado neste cliente");
  }
  this._method = String(method).toUpperCase();
  this._url = String(url);
  this.readyState = 1;
  this._fire("readystatechange");
};
XMLHttpRequest.prototype.setRequestHeader = function (name, value) {
  this._headers[String(name).toLowerCase()] = String(value);
};
XMLHttpRequest.prototype.getResponseHeader = function (name) {
  var value = this._responseHeaders[String(name).toLowerCase()];
  return value === undefined ? null : value;
};
XMLHttpRequest.prototype.getAllResponseHeaders = function () {
  var self = this;
  return Object.keys(this._responseHeaders).map(function (k) {
    return k + ": " + self._responseHeaders[k];
  }).join("\r\n");
};
XMLHttpRequest.prototype.overrideMimeType = function () {};
XMLHttpRequest.prototype.addEventListener = function (type, fn) {
  (this._listeners[type] = this._listeners[type] || []).push(fn);
};
XMLHttpRequest.prototype.removeEventListener = function (type, fn) {
  var list = this._listeners[type] || [];
  this._listeners[type] = list.filter(function (f) { return f !== fn; });
};
XMLHttpRequest.prototype._fire = function (type) {
  var event = { type: type, target: this };
  var handler = this["on" + type];
  if (typeof handler === "function") {
    try { handler.call(this, event); } catch (e) {}
  }
  (this._listeners[type] || []).slice().forEach(function (fn) {
    try { fn.call(this, event); } catch (e) {}
  }.bind(this));
};
XMLHttpRequest.prototype.send = function (body) {
  var headers = new Headers(this._headers);
  var bodyPart = __net_body(body === undefined ? null : body, headers);
  var request = {
    method: this._method || "GET", url: this._url || "",
    credentials: this.withCredentials ? "include" : "same-origin",
    headers: Object.keys(headers._map).map(function (k) { return [k, headers._map[k]]; }),
    body: bodyPart ? (bodyPart.body || null) : null,
    bodyBase64: bodyPart ? (bodyPart.bodyBase64 || null) : null
  };
  this._netId = __net_enqueue(request, { kind: "xhr", xhr: this });
};
XMLHttpRequest.prototype.abort = function () {
  if (this._netId) delete __net_pending[this._netId];
  this.readyState = 4;
  this._fire("abort");
  this._fire("loadend");
};
window.XMLHttpRequest = XMLHttpRequest;

function __net_resolve(id, raw) {
  var pending = __net_pending[id];
  delete __net_pending[id];
  if (!pending) return;
  var payload;
  try { payload = JSON.parse(raw); } catch (e) { payload = { ok: false, error: String(e) }; }
  if (pending.kind === "fetch") {
    if (payload.ok) pending.resolve(__net_response(payload));
    else pending.reject(new TypeError(payload.error || "fetch falhou"));
    return;
  }
  var xhr = pending.xhr;
  xhr.readyState = 4;
  if (payload.ok) {
    xhr.status = payload.status;
    xhr.statusText = payload.statusText || "";
    xhr.responseURL = payload.url || "";
    (payload.headers || []).forEach(function (pair) {
      xhr._responseHeaders[pair[0].toLowerCase()] = pair[1];
    });
    var binary = payload.bodyBase64 ? atob(payload.bodyBase64) : "";
    var bytes = new Uint8Array(binary.length);
    for (var i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
    xhr.responseText = new TextDecoder().decode(bytes);
    if (xhr.responseType === "json") {
      try { xhr.response = JSON.parse(xhr.responseText); }
      catch (e) { xhr.response = null; }
    } else if (xhr.responseType === "arraybuffer") {
      xhr.response = bytes.buffer;
    } else if (xhr.responseType === "blob") {
      xhr.response = new Blob([bytes],
        { type: xhr.getResponseHeader("content-type") || "" });
    } else {
      xhr.response = xhr.responseText;
    }
    xhr._fire("readystatechange");
    xhr._fire("load");
    xhr._fire("loadend");
  } else {
    xhr.status = 0;
    xhr._fire("readystatechange");
    xhr._fire("error");
    xhr._fire("loadend");
  }
}
