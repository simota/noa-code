(() => {
  const host = globalThis.__host;
  delete globalThis.__host;
  const utf8 = globalThis.__utf8;
  delete globalThis.__utf8;
  globalThis.TextEncoder = class TextEncoder {
    get encoding() { return 'utf-8'; }
    encode(input = '') { return utf8(input); }
  };

  const __mods = [];
  const state = new Map();
  const stateKey = ({ plugin, key, requestId }, owner) => {
    if (typeof plugin !== 'string' || typeof key !== 'string') {
      throw new TypeError('state requires a plugin and key');
    }
    if (owner !== undefined && plugin !== owner) throw new Error('cannot write another plugin’s state');
    if (requestId !== undefined && typeof requestId !== 'string') {
      throw new TypeError('state requestId must be a string');
    }
    return JSON.stringify([plugin, key, requestId]);
  };
  const stateFor = (mod) => Object.freeze({
    async get(ref) {
      const item = state.get(stateKey(ref));
      return item ? JSON.parse(item) : { version: 0, value: undefined };
    },
    async set(ref, value, { ifVersion } = {}) {
      const key = stateKey(ref, mod.name);
      const item = state.get(key);
      const version = item ? JSON.parse(item).version : 0;
      if (ifVersion !== undefined && ifVersion !== version) return { isSet: false, version };
      state.set(key, JSON.stringify({ version: version + 1, value }));
      return { isSet: true, version: version + 1 };
    },
  });

  const __same = (want, have) =>
    want === have ||
    (typeof want === 'object' && want !== null && JSON.stringify(want) === JSON.stringify(have));

  const __fieldMatches = (want, have) => {
    if (want instanceof RegExp) {
      want.lastIndex = 0;
      return typeof have === 'string' && want.test(have);
    }
    if (Array.isArray(want)) return want.some((value) => __fieldMatches(value, have));
    return __same(want, have);
  };

  const __applies = (hook, e, owner) => {
    const matcher = hook.matcher ?? {};
    if (owner !== null) {
      const plugin = matcher.plugin;
      const reaches =
        plugin === undefined
          ? hook.mod.name === owner
          : plugin === '*' || __fieldMatches(plugin, owner);
      if (!reaches) return false;
    }
    return Object.keys(matcher).every(
      (key) => key === 'plugin' || __fieldMatches(matcher[key], e?.[key]),
    );
  };

  const __debug = (text) => host('', 'debug', JSON.stringify({ text }));

  const __call = (mod, method, args) => {
    const reply = JSON.parse(host(mod.id, method, JSON.stringify(args === undefined ? null : args)));
    if ('error' in reply) throw new Error(`${method}: ${reply.error}`);
    return reply.value;
  };

  const __element = (mod, type) => (props) => {
    const { children, ...rest } = props ?? {};
    const element = { type, props: rest };
    if (type === 'Image') element.image = { plugin: mod.name };
    else if (children !== undefined) element.children = [children].flat(32)
      .filter(child => child != null && typeof child !== 'boolean');
    return Object.freeze(element);
  };

  const __api = (mod) => {
    const elements = Object.freeze({
      Box: __element(mod, 'Box'),
      Text: __element(mod, 'Text'),
      Image: __element(mod, 'Image'),
      Button: __element(mod, 'Text'),
    });
    return Object.freeze({
      plugin: Object.freeze({ name: mod.name }),
      state: stateFor(mod),
      clock: Object.freeze({ now: async () => Date.now() }),
      ui: Object.freeze({
        resolve: () => elements,
        invalidate: async (event) => __call(mod, 'ui.invalidate', { event }),
      }),
    });
  };

  const __load = async (id, name, tier, register, options) => {
    const mod = { id, name, tier, hooks: [] };
    mod.api = __api(mod);
    const unmatched = new Set();
    const on = (event, matcherOrHandler, maybeHandler) => {
      const [matcher, handler] =
        typeof matcherOrHandler === 'function'
          ? [null, matcherOrHandler]
          : [matcherOrHandler ?? null, maybeHandler];
      if (typeof event !== 'string') throw new TypeError('on: the event name is a string');
      if (typeof handler !== 'function') {
        throw new TypeError(`on("${event}"): the handler is a function`);
      }
      if (matcher === null) {
        if (unmatched.has(event)) {
          throw new Error(`on("${event}") is registered twice without a matcher`);
        }
        unmatched.add(event);
      }
      const hook = { mod, event, matcher, handler, failure: null };
      mod.hooks.push(hook);
      const registration = {
        catch: (failure) => {
          hook.failure = failure;
          return registration;
        },
      };
      return registration;
    };
    if (typeof register !== 'function') {
      throw new TypeError('the hooks module exports no register function');
    }
    await register(on, JSON.parse(options));
    __mods.push(mod);
    return JSON.stringify([...new Set(mod.hooks.map((hook) => hook.event))]);
  };

  const __dispatch = async (event, value, owner, engine) => {
    const hooks = __mods.flatMap((mod) => mod.hooks).filter((hook) => hook.event === event);
    const fallback = JSON.parse(engine);
    let passed = null;
    const run = async (start, current) => {
      const position = hooks.findIndex(
        (hook, index) => index >= start && __applies(hook, current, owner),
      );
      if (position < 0) {
        passed = current;
        return fallback;
      }
      const hook = hooks[position];
      const next = async (changed) => {
        next.called = true;
        next.result = await run(position + 1, changed === undefined ? current : changed);
        return next.result;
      };
      next.called = false;
      next.event = current;
      try {
        return await hook.handler(hook.mod.api, current, next);
      } catch (error) {
        next.error = { kind: 'threw', message: String(error) };
        if (hook.failure !== null) {
          try {
            return await hook.failure(hook.mod.api, current, next);
          } catch (again) {
            __debug(`${hook.mod.name}: ${event} catch handler threw ${again}`);
          }
        }
        __debug(`${hook.mod.name}: ${event} hook skipped: threw ${error}`);
        return next.called ? next.result : next(current);
      }
    };
    const result = await run(0, JSON.parse(value));
    return JSON.stringify({ result: result === undefined ? null : result, passed });
  };

  globalThis.__load = __load;
  globalThis.__dispatch = __dispatch;
})();
