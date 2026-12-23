pub(super) const WORKFLOW_PRELUDE: &str = r#"
(() => {
  const OriginalDate = globalThis.Date;
  function DeterministicDate(...args) {
    if (new.target === undefined) {
      throw new Error("Date() called as a function is disabled in workflow scripts for deterministic replay; pass timestamps through args.");
    }
    if (args.length === 0) {
      throw new Error("new Date() without arguments is disabled in workflow scripts for deterministic replay; pass timestamps through args.");
    }
    return new OriginalDate(...args);
  }
  DeterministicDate.prototype = OriginalDate.prototype;
  Object.defineProperty(OriginalDate.prototype, "constructor", {
    value: DeterministicDate,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  DeterministicDate.UTC = OriginalDate.UTC.bind(OriginalDate);
  DeterministicDate.parse = OriginalDate.parse.bind(OriginalDate);
  DeterministicDate.now = function now() {
    throw new Error("Date.now() is disabled in workflow scripts for deterministic replay; pass timestamps through args.");
  };
  globalThis.Date = DeterministicDate;
  Math.random = function random() {
    throw new Error("Math.random() is disabled in workflow scripts for deterministic replay.");
  };
  if (typeof globalThis.Temporal === "object" && globalThis.Temporal !== null) {
    const blocked = function now() {
      throw new Error("Temporal.Now is disabled in workflow scripts for deterministic replay; pass timestamps through args.");
    };
    const now = {};
    for (const key of Object.getOwnPropertyNames(globalThis.Temporal.Now || {})) {
      now[key] = blocked;
    }
    Object.defineProperty(globalThis.Temporal, "Now", {
      value: Object.freeze(now),
      writable: false,
      enumerable: false,
      configurable: false,
    });
  }

  globalThis.console = Object.freeze({
    log: (...parts) => __host_notify("log", { message: parts.map(String).join(" ") }),
    info: (...parts) => __host_notify("log", { message: parts.map(String).join(" ") }),
    warn: (...parts) => __host_notify("log", { message: parts.map(String).join(" ") }),
    error: (...parts) => __host_notify("log", { message: parts.map(String).join(" ") }),
  });

  globalThis.phase = function phase(title) {
    __host_notify("phase", { title: String(title) });
  };

  globalThis.log = function log(message) {
    __host_notify("log", { message: String(message) });
  };

  const agentFailures = new WeakSet();

  globalThis.agent = function agent(prompt, options) {
    return __host_call("agent", {
      prompt: String(prompt),
      options: options === undefined ? null : options,
    }).catch((error) => {
      if (error !== null && typeof error === "object") {
        agentFailures.add(error);
      }
      throw error;
    });
  };

  function nullForAgentFailure(error) {
    if (
      error !== null &&
      typeof error === "object" &&
      agentFailures.has(error) &&
      !(typeof error.message === "string" && error.message.includes("schema contradiction"))
    ) {
      return null;
    }
    throw error;
  }

  globalThis.parallel = function parallel(tasks) {
    if (!Array.isArray(tasks)) {
      return Promise.reject(new TypeError("parallel() requires an array of tasks"));
    }
    if (tasks.length > 4096) {
      return Promise.reject(new RangeError("parallel() accepts at most 4096 items"));
    }
    return Promise.all(
      tasks.map((task) =>
        Promise.resolve()
          .then(() => (typeof task === "function" ? task() : task))
          .catch(nullForAgentFailure)
      )
    );
  };

  globalThis.pipeline = function pipeline(items, fn) {
    if (!Array.isArray(items)) {
      return Promise.reject(new TypeError("pipeline() requires an array of items"));
    }
    if (typeof fn !== "function") {
      return Promise.reject(new TypeError("pipeline() requires a callback function"));
    }
    if (items.length > 4096) {
      return Promise.reject(new RangeError("pipeline() accepts at most 4096 items"));
    }
    return Promise.all(
      items.map((item, index) =>
        Promise.resolve()
          .then(() => fn(item, index))
          .catch(nullForAgentFailure)
      )
    );
  };
})();
"#;

pub(super) const CODE_MODE_PRELUDE: &str = r#"
(() => {
  globalThis.console = Object.freeze({
    log: (...args) => __console_log(...args),
    info: (...args) => __console_log(...args),
    debug: (...args) => __console_log(...args),
    warn: (...args) => __console_error(...args),
    error: (...args) => __console_error(...args),
  });

  function shellEscape(value) {
    const text = String(value);
    return "'" + text.replace(/'/g, "'\\''") + "'";
  }

  function makeShellHandle(command, opts) {
    const state = {
      command,
      cwd: opts && opts.cwd ? String(opts.cwd) : null,
      nothrow: Boolean(opts && opts.nothrow),
      started: null,
    };

    function run() {
      if (!state.started) {
        state.started = __host_call("bash", {
          command: state.command,
          cwd: state.cwd,
          nothrow: state.nothrow,
        }).then((res) => {
          const out = {
            exitCode: res.exitCode,
            stdout: res.stdout,
            stderr: res.stderr,
            text: () => res.stdout,
            json: () => JSON.parse(res.stdout),
            lines: () => (res.stdout ? res.stdout.replace(/\r?\n$/, "").split(/\r?\n/) : []),
          };
          return out;
        });
      }
      return state.started;
    }

    const handle = {
      then(onFulfilled, onRejected) {
        return run().then(onFulfilled, onRejected);
      },
      catch(onRejected) {
        return run().catch(onRejected);
      },
      finally(onFinally) {
        return run().finally(onFinally);
      },
      nothrow(enabled = true) {
        state.nothrow = Boolean(enabled);
        return handle;
      },
      cwd(dir) {
        state.cwd = String(dir);
        return handle;
      },
      quiet() {
        return handle;
      },
      text() {
        return run().then((res) => res.stdout);
      },
      json() {
        return run().then((res) => JSON.parse(res.stdout));
      },
      lines() {
        return run().then((res) => (res.stdout ? res.stdout.replace(/\r?\n$/, "").split(/\r?\n/) : []));
      },
    };
    return handle;
  }

  globalThis.$ = function $(strings, ...values) {
    let command = "";
    if (Array.isArray(strings)) {
      for (let i = 0; i < strings.length; i++) {
        command += strings[i];
        if (i < values.length) {
          const val = values[i];
          if (Array.isArray(val)) {
            command += val.map(shellEscape).join(" ");
          } else {
            command += shellEscape(val);
          }
        }
      }
    } else {
      command = String(strings);
    }
    return makeShellHandle(command, null);
  };

  globalThis.bash = function bash(command, opts) {
    return __host_call("bash", {
      command: String(command),
      cwd: opts && opts.cwd ? String(opts.cwd) : null,
      nothrow: Boolean(opts && opts.nothrow),
    });
  };

  globalThis.read = function read(path, opts) {
    if (path && typeof path === "object") {
      return __host_call("read", path);
    }
    return __host_call("read", Object.assign({ path: String(path) }, opts || {}));
  };

  globalThis.edit = function edit(path, oldString, newString, opts) {
    if (path && typeof path === "object") {
      return __host_call("edit", path);
    }
    return __host_call(
      "edit",
      Object.assign(
        { path: String(path), old: String(oldString), new: String(newString) },
        opts || {}
      )
    );
  };

  globalThis.write = function write(path, content) {
    if (path && typeof path === "object") {
      return __host_call("write", path);
    }
    return __host_call("write", { path: String(path), content: String(content) });
  };

  globalThis.grep = function grep(pattern, opts) {
    if (pattern && typeof pattern === "object") {
      return __host_call("grep", pattern);
    }
    return __host_call("grep", Object.assign({ pattern: String(pattern) }, opts || {}));
  };

  globalThis.glob = function glob(pattern, opts) {
    if (pattern && typeof pattern === "object") {
      return __host_call("glob", pattern);
    }
    return __host_call("glob", Object.assign({ pattern: String(pattern) }, opts || {}));
  };

  globalThis.tool = function tool(name, input) {
    return __host_call("tool", { name: String(name), input: input === undefined ? {} : input });
  };

  globalThis.__resolve_deep = async function __resolve_deep(value) {
    if (value && (typeof value === "object" || typeof value === "function") && typeof value.then === "function") {
      return __resolve_deep(await value);
    }
    if (Array.isArray(value)) {
      return Promise.all(value.map(__resolve_deep));
    }
    if (value && typeof value === "object") {
      const entries = Object.entries(value);
      const out = {};
      for (const [key, item] of entries) {
        if (typeof item === "function") {
          continue;
        }
        out[key] = await __resolve_deep(item);
      }
      return out;
    }
    return value;
  };
})();
"#;
