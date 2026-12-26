(function (__host) {
  "use strict";

  // Capture primordials before any extension script executes so scripts mutating
  // built-ins (JSON, Promise, Array.prototype, Map.prototype, ...) cannot break the host bridge.
  const Object_ = Object;
  const Array_ = Array;
  const Promise_ = Promise;
  const Map_ = Map;
  const Set_ = Set;
  const Error_ = Error;
  const TypeError_ = TypeError;
  const String_ = String;
  const Number_ = Number;
  const Boolean_ = Boolean;
  const Math_ = Math;
  const JSON_ = JSON;
  const Reflect_ = Reflect;

  const defineProperty = Object_.defineProperty;
  const freeze = Object_.freeze;
  const isArray = Array_.isArray;
  const jsonStringify = JSON_.stringify;
  const jsonParse = JSON_.parse;
  const reflectApply = Reflect_.apply;
  const isFinite_ = Number_.isFinite;
  const mathFloor = Math_.floor;
  const mathMax = Math_.max;
  const mathMin = Math_.min;

  const mapGet = Map_.prototype.get;
  const mapSet = Map_.prototype.set;
  const mapDelete = Map_.prototype.delete;

  const setAdd = Set_.prototype.add;
  const setDelete = Set_.prototype.delete;
  const setHas = Set_.prototype.has;
  const setForEach = Set_.prototype.forEach;

  const promiseThen = Promise_.prototype.then;
  const promiseResolve = Promise_.resolve;

  const arrPush = Array_.prototype.push;
  const arrJoin = Array_.prototype.join;
  const strSlice = String_.prototype.slice;

  const MAX_LOG_CHARS = 4000;
  const MAX_TIMER_MS = 2147483647;

  const views = new Map_();
  const commands = new Map_();
  const pendingRequests = new Map_();
  const timers = new Map_();
  const workspaceListeners = new Set_();

  let currentFolder = __host.initialFolder();
  let nextTimerId = 1;

  function safeToString(val) {
    try {
      return String_(val);
    } catch (_) {
      return "[unprintable]";
    }
  }

  function safeJsonStringify(val) {
    try {
      const s = jsonStringify(val);
      if (s !== undefined) return s;
    } catch (_) {
      // Fall through to cycle/BigInt-safe serializer.
    }
    const seen = new Set_();
    try {
      const s = jsonStringify(val, function (_key, value) {
        if (typeof value === "bigint") {
          return String_(value) + "n";
        }
        if (typeof value === "object" && value !== null) {
          if (reflectApply(setHas, seen, [value])) {
            return "[Circular]";
          }
          reflectApply(setAdd, seen, [value]);
        }
        return value;
      });
      return s === undefined ? safeToString(val) : s;
    } catch (_) {
      return safeToString(val);
    }
  }

  function formatArg(val) {
    if (typeof val === "string") return val;
    if (val === undefined) return "undefined";
    if (val === null) return "null";
    const t = typeof val;
    if (t === "boolean" || t === "number" || t === "bigint" || t === "symbol") {
      return safeToString(val);
    }
    if (t === "function") {
      const name = val.name ? ": " + safeToString(val.name) : "";
      return "[Function" + name + "]";
    }
    if (val instanceof Error_) {
      const pair = extractError(val);
      return pair[1] || pair[0];
    }
    return safeJsonStringify(val);
  }

  function isOomError(err) {
    if (err === null || (typeof err !== "object" && typeof err !== "function")) return false;
    try {
      return err.name === "InternalError" && err.message === "out of memory";
    } catch (_) {
      return false;
    }
  }

  function extractError(err) {
    if (err !== null && (typeof err === "object" || typeof err === "function")) {
      let name = "";
      let message = "";
      let stack = "";
      try {
        if (err.name !== undefined && err.name !== null) {
          name = safeToString(err.name);
        }
      } catch (_) {}
      try {
        if (err.message !== undefined && err.message !== null) {
          message = safeToString(err.message);
        }
      } catch (_) {}
      try {
        if (typeof err.stack === "string") {
          stack = err.stack;
        }
      } catch (_) {}
      const msg = message || (name || safeToString(err));
      let fullStack = "";
      if (stack) {
        const header = name ? (message ? name + ": " + message : name) : msg;
        fullStack = header ? header + "\n" + stack : stack;
      }
      return [msg, fullStack];
    }
    return [safeToString(err), ""];
  }

  function emitLog(level, argsLike) {
    const parts = [];
    for (let i = 0; i < argsLike.length; i++) {
      reflectApply(arrPush, parts, [formatArg(argsLike[i])]);
    }
    let text = reflectApply(arrJoin, parts, [" "]);
    if (text.length > MAX_LOG_CHARS) {
      text = reflectApply(strSlice, text, [0, MAX_LOG_CHARS]);
    }
    __host.log(level, text);
  }

  function makeRejected(err) {
    return new Promise_(function (_resolve, reject) {
      reject(err);
    });
  }

  function sendRequest(method, params) {
    let paramsJson;
    try {
      paramsJson = jsonStringify(params);
      if (paramsJson === undefined) paramsJson = "null";
    } catch (err) {
      return makeRejected(err);
    }
    return new Promise_(function (resolve, reject) {
      const id = __host.sendRequest(method, paramsJson);
      if (!id) {
        reject(new Error_("요청을 보낼 수 없어요."));
        return;
      }
      reflectApply(mapSet, pendingRequests, [id, [resolve, reject]]);
    });
  }

  function settlePromiseOrValue(value, onOk, onErr) {
    if (value instanceof Promise_) {
      reflectApply(promiseThen, value, [onOk, onErr]);
      return;
    }
    if (value !== null && (typeof value === "object" || typeof value === "function")) {
      let thenFn;
      try {
        thenFn = value.then;
      } catch (err) {
        onErr(err);
        return;
      }
      if (typeof thenFn === "function") {
        let settled = false;
        try {
          reflectApply(thenFn, value, [
            function (v) {
              if (!settled) {
                settled = true;
                onOk(v);
              }
            },
            function (e) {
              if (!settled) {
                settled = true;
                onErr(e);
              }
            },
          ]);
        } catch (err) {
          if (!settled) {
            settled = true;
            onErr(err);
          }
        }
        return;
      }
    }
    onOk(value);
  }

  // ---------- console ----------

  const consoleObj = freeze({
    log: function () {
      emitLog("info", arguments);
    },
    info: function () {
      emitLog("info", arguments);
    },
    debug: function () {
      emitLog("info", arguments);
    },
    warn: function () {
      emitLog("warn", arguments);
    },
    error: function () {
      emitLog("error", arguments);
    },
  });

  // ---------- timers & microtasks ----------

  function scheduleTimer(repeat, fn, ms, argsLike) {
    if (typeof fn !== "function") {
      throw new TypeError_("Timer callback must be a function");
    }
    const extra = [];
    for (let i = 2; i < argsLike.length; i++) {
      reflectApply(arrPush, extra, [argsLike[i]]);
    }
    let delay = Number_(ms);
    if (!isFinite_(delay) || delay < 0) delay = 0;
    delay = mathMin(mathMax(0, mathFloor(delay)), MAX_TIMER_MS);

    const id = nextTimerId++;
    if (!__host.setTimer(id, delay, repeat)) {
      throw new Error_("타이머 한도를 넘었어요.");
    }
    reflectApply(mapSet, timers, [id, [fn, extra, repeat]]);
    return id;
  }

  function cancelTimer(id) {
    const num = Number_(id);
    if (!isFinite_(num)) return;
    reflectApply(mapDelete, timers, [num]);
    __host.clearTimer(num);
  }

  function setTimeoutFn(fn, ms) {
    return scheduleTimer(false, fn, ms, arguments);
  }

  function setIntervalFn(fn, ms) {
    return scheduleTimer(true, fn, ms, arguments);
  }

  function queueMicrotaskFn(fn) {
    if (typeof fn !== "function") {
      throw new TypeError_("queueMicrotask callback must be a function");
    }
    const resolved = reflectApply(promiseResolve, Promise_, [undefined]);
    reflectApply(promiseThen, resolved, [
      function () {
        fn();
      },
      undefined,
    ]);
  }

  // ---------- baton API ----------

  function makeStorage(scope) {
    return freeze({
      get: function (key) {
        if (typeof key !== "string") {
          return makeRejected(new TypeError_("storage key must be a string"));
        }
        return sendRequest("storage.get", { scope: scope, key: key });
      },
      set: function (key, value) {
        if (typeof key !== "string") {
          return makeRejected(new TypeError_("storage key must be a string"));
        }
        return sendRequest("storage.set", {
          scope: scope,
          key: key,
          value: value === undefined ? null : value,
        });
      },
      delete: function (key) {
        if (typeof key !== "string") {
          return makeRejected(new TypeError_("storage key must be a string"));
        }
        return sendRequest("storage.delete", { scope: scope, key: key });
      },
      keys: function () {
        return sendRequest("storage.keys", { scope: scope });
      },
    });
  }

  const workspaceStorage = makeStorage("workspace");
  const globalStorageBase = makeStorage("global");
  const storageObj = freeze({
    get: globalStorageBase.get,
    set: globalStorageBase.set,
    delete: globalStorageBase.delete,
    keys: globalStorageBase.keys,
    workspace: workspaceStorage,
  });

  const workspaceObj = {};
  defineProperty(workspaceObj, "name", {
    get: function () {
      return currentFolder;
    },
    enumerable: true,
    configurable: false,
  });
  defineProperty(workspaceObj, "onChange", {
    value: function (fn) {
      if (typeof fn !== "function") {
        throw new TypeError_("workspace.onChange listener must be a function");
      }
      reflectApply(setAdd, workspaceListeners, [fn]);
      return function () {
        reflectApply(setDelete, workspaceListeners, [fn]);
      };
    },
    writable: false,
    enumerable: true,
    configurable: false,
  });
  freeze(workspaceObj);

  const viewsObj = freeze({
    provide: function (id, fn) {
      if (typeof id !== "string" || id.length === 0) {
        throw new TypeError_("view id must be a non-empty string");
      }
      if (typeof fn !== "function") {
        throw new TypeError_("view provider must be a function");
      }
      reflectApply(mapSet, views, [id, fn]);
    },
    refresh: function (id, key) {
      if (typeof id !== "string" || id.length === 0) {
        return makeRejected(new TypeError_("view id must be a non-empty string"));
      }
      return sendRequest("views.refresh", {
        view: id,
        key: key === undefined ? null : key,
      });
    },
    open: function (opts) {
      if (opts === null || typeof opts !== "object" || typeof opts.view !== "string" || opts.view.length === 0) {
        return makeRejected(new TypeError_("views.open requires { view }"));
      }
      return sendRequest("views.open", {
        view: opts.view,
        key: opts.key === undefined || opts.key === null ? "" : String_(opts.key),
        title: opts.title === undefined ? null : opts.title,
        params: opts.params === undefined ? null : opts.params,
      });
    },
  });

  const commandsObj = freeze({
    on: function (id, fn) {
      if (typeof id !== "string" || id.length === 0) {
        throw new TypeError_("command id must be a non-empty string");
      }
      if (typeof fn !== "function") {
        throw new TypeError_("command handler must be a function");
      }
      reflectApply(mapSet, commands, [id, fn]);
      return function () {
        if (reflectApply(mapGet, commands, [id]) === fn) {
          reflectApply(mapDelete, commands, [id]);
        }
      };
    },
    run: function (id, args) {
      if (typeof id !== "string" || id.length === 0) {
        return makeRejected(new TypeError_("command id must be a non-empty string"));
      }
      const fn = reflectApply(mapGet, commands, [id]);
      if (typeof fn !== "function") {
        return makeRejected(new Error_("Unknown command: " + id));
      }
      return new Promise_(function (resolve, reject) {
        let out;
        try {
          out = fn(args);
        } catch (err) {
          reject(err);
          return;
        }
        settlePromiseOrValue(out, resolve, reject);
      });
    },
  });

  const uiObj = freeze({
    toast: function (text, opts) {
      const tone = opts !== null && typeof opts === "object" && opts.tone !== undefined ? opts.tone : "normal";
      return sendRequest("ui.toast", {
        text: String_(text),
        tone: tone,
      });
    },
    confirm: function (opts) {
      const o = opts !== null && typeof opts === "object" ? opts : {};
      return sendRequest("ui.confirm", {
        title: o.title === undefined ? "" : String_(o.title),
        text: o.text === undefined ? "" : String_(o.text),
        ok: o.ok === undefined || o.ok === null ? null : String_(o.ok),
        danger: Boolean_(o.danger),
      });
    },
    input: function (opts) {
      const o = opts !== null && typeof opts === "object" ? opts : {};
      return sendRequest("ui.input", {
        title: o.title === undefined ? "" : String_(o.title),
        value: o.value === undefined || o.value === null ? "" : String_(o.value),
        placeholder: o.placeholder === undefined || o.placeholder === null ? "" : String_(o.placeholder),
      });
    },
  });

  const editorObj = freeze({
    open: function (path, opts) {
      if (typeof path !== "string" || path.length === 0) {
        return makeRejected(new TypeError_("editor.open requires a path string"));
      }
      let line = null;
      if (opts !== null && typeof opts === "object" && opts.line !== undefined && opts.line !== null) {
        line = Number_(opts.line);
      }
      return sendRequest("editor.open", {
        path: path,
        line: line,
      });
    },
  });

  const batonObj = freeze({
    api: 1,
    workspace: workspaceObj,
    views: viewsObj,
    commands: commandsObj,
    storage: storageObj,
    ui: uiObj,
    editor: editorObj,
  });

  // Expose frozen `baton` and globals; internal dispatch stays hidden in the return value.
  defineProperty(globalThis, "baton", {
    value: batonObj,
    writable: false,
    enumerable: true,
    configurable: false,
  });
  defineProperty(globalThis, "console", {
    value: consoleObj,
    writable: false,
    enumerable: true,
    configurable: false,
  });
  defineProperty(globalThis, "setTimeout", {
    value: setTimeoutFn,
    writable: true,
    enumerable: true,
    configurable: true,
  });
  defineProperty(globalThis, "clearTimeout", {
    value: cancelTimer,
    writable: true,
    enumerable: true,
    configurable: true,
  });
  defineProperty(globalThis, "setInterval", {
    value: setIntervalFn,
    writable: true,
    enumerable: true,
    configurable: true,
  });
  defineProperty(globalThis, "clearInterval", {
    value: cancelTimer,
    writable: true,
    enumerable: true,
    configurable: true,
  });
  defineProperty(globalThis, "queueMicrotask", {
    value: queueMicrotaskFn,
    writable: true,
    enumerable: true,
    configurable: true,
  });

  // ---------- internal host callbacks (never attached to globalThis) ----------

  function onCall(callId, kind, name, key, payloadJson) {
    let fn;
    let arg;
    let parsed;
    try {
      parsed = jsonParse(payloadJson);
    } catch (err) {
      const pair = extractError(err);
      __host.finishCall(callId, false, pair[0], pair[1]);
      return;
    }

    if (kind === "view") {
      fn = reflectApply(mapGet, views, [name]);
      if (typeof fn !== "function") {
        __host.finishCall(callId, false, "Unknown view: " + name, "");
        return;
      }
      arg = { key: key, params: parsed };
    } else {
      fn = reflectApply(mapGet, commands, [name]);
      if (typeof fn !== "function") {
        __host.finishCall(callId, false, "Unknown command: " + name, "");
        return;
      }
      arg = parsed;
    }

    let result;
    try {
      result = fn(arg);
    } catch (err) {
      if (isOomError(err)) {
        __host.oom();
        return;
      }
      const pair = extractError(err);
      __host.finishCall(callId, false, pair[0], pair[1]);
      return;
    }

    settlePromiseOrValue(
      result,
      function (value) {
        let outJson;
        try {
          outJson = value === undefined ? "null" : jsonStringify(value);
          if (outJson === undefined) outJson = "null";
        } catch (err) {
          if (isOomError(err)) {
            __host.oom();
            return;
          }
          const pair = extractError(err);
          __host.finishCall(callId, false, pair[0], pair[1]);
          return;
        }
        __host.finishCall(callId, true, outJson, "");
      },
      function (err) {
        if (isOomError(err)) {
          __host.oom();
          return;
        }
        const pair = extractError(err);
        __host.finishCall(callId, false, pair[0], pair[1]);
      }
    );
  }

  function onReply(reqId, ok, payloadOrErr) {
    const entry = reflectApply(mapGet, pendingRequests, [reqId]);
    if (!entry) return;
    reflectApply(mapDelete, pendingRequests, [reqId]);
    if (ok) {
      let parsed;
      try {
        parsed = jsonParse(payloadOrErr);
      } catch (err) {
        entry[1](err);
        return;
      }
      entry[0](parsed);
    } else {
      entry[1](new Error_(payloadOrErr));
    }
  }

  function onFolder(nameOrNull) {
    currentFolder = nameOrNull;
    const snapshot = [];
    reflectApply(setForEach, workspaceListeners, [
      function (fn) {
        reflectApply(arrPush, snapshot, [fn]);
      },
    ]);
    for (let i = 0; i < snapshot.length; i++) {
      try {
        snapshot[i](currentFolder);
      } catch (err) {
        if (isOomError(err)) {
          __host.oom();
          return;
        }
        const pair = extractError(err);
        __host.log("error", pair[1] || pair[0]);
      }
    }
  }

  function onTimer(timerId) {
    const entry = reflectApply(mapGet, timers, [timerId]);
    if (!entry) return;
    const fn = entry[0];
    const args = entry[1];
    const repeat = entry[2];
    if (!repeat) {
      reflectApply(mapDelete, timers, [timerId]);
    }
    try {
      reflectApply(fn, undefined, isArray(args) ? args : []);
    } catch (err) {
      if (isOomError(err)) {
        __host.oom();
        return;
      }
      const pair = extractError(err);
      __host.log("error", pair[1] || pair[0]);
    }
  }

  return {
    onCall: onCall,
    onReply: onReply,
    onFolder: onFolder,
    onTimer: onTimer,
  };
})
