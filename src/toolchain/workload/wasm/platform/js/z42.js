// Shared browser / Node binding for z42_host.h (wasm32, little endian).
// Each module instance owns one host session. A memory.grow detaches old views,
// so never retain a view across an allocation or a call into the runtime.
let api, pending, options, asset;
const encoder = new TextEncoder();
const decoder = new TextDecoder();
const bytes = () => new Uint8Array(api.memory.buffer);
const view = () => new DataView(api.memory.buffer);
const word = p => view().getUint32(p, true);
const string = p => decoder.decode(bytes().subarray(p, bytes().indexOf(0, p)));
const names = {1:'AlreadyInit', 2:'NotInit', 3:'BadConfig', 4:'FeatureOff', 10:'BadZbc',
    20:'EntryNotFound', 21:'ArgMismatch', 30:'VmException', 31:'Fatal', 99:'Internal'};

export class Z42VMError extends Error {
    constructor(status, message) {
        super(message);
        this.status = status;
        this.name = 'Z42VM' + (names[status] ?? 'Internal');
    }
}

function frame(body) {
    const allocations = [];
    function alloc(size) {
        const ptr = api.z42_web_alloc(size) >>> 0;
        allocations.push([ptr, size]);
        return ptr;
    }
    function copy(data) {
        const ptr = alloc(data.length);
        bytes().set(data, ptr);
        return ptr;
    }
    function text(value) {
        if (value == null) return 0;
        if (typeof value !== 'string' || value.includes('\0'))
            throw new Z42VMError(3, 'Expected a string without NUL');
        return copy(encoder.encode(value + '\0'));
    }
    function check(status, host = 0) {
        if (!status) return;
        const error = alloc(8);
        api.z42_host_last_error(error, host);
        const message = word(error + 4);
        throw new Z42VMError(status, message ? string(message) : names[status]);
    }
    try { return body({alloc, copy, text, check}); }
    finally { for (const [p, size] of allocations) api.z42_web_free(p, size); }
}

function sink(name) {
    return (p, n) => {
        // Never unwind a JS callback through Rust.
        try { options?.[name]?.(bytes().slice(p, p + n)); }
        catch (e) { console.error(e); }
    };
}
const imports = {z42: {
    stdout: sink('stdoutHandler'), stderr: sink('stderrHandler'),
    debug_stop(file, size, line, column, name, len) {
        const decode = (p, n) => decoder.decode(bytes().subarray(p, p + n));
        const stop = {file: decode(file, size), line, column, functionName: decode(name, len)};
        // A browser cannot park the interpreter waiting for another thread.
        // Copy the location first. Never unwind a callback through the VM.
        try {
            if (options?.onBreakpoint) options.onBreakpoint(stop);
            else { debugger; }
        } catch (e) { console.error(e); }
    },
    receive(p, n) { asset = bytes().slice(p, p + n); },
    resolve(req, writer) {
        try {
            const resolver = options?.fileResolver;
            if (!resolver) return 0;
            const name = string(word(req + 8)), kind = word(req + 4);
            const data = typeof resolver === 'function' ? resolver(name, kind) : resolver.resolve(name, kind);
            if (data == null) return 0;
            if (!(data instanceof Uint8Array)) return -1;
            return frame(({copy}) => api.z42_host_file_write(writer, copy(data), data.length) ? -1 : 1);
        } catch { return -1; }
    }
}};

export default async function init(input = new URL('./z42.wasm', import.meta.url)) {
    if (api) return;
    if (!pending) pending = (async () => {
        const data = input instanceof URL ? await (await fetch(input)).arrayBuffer() : input;
        const {instance} = await WebAssembly.instantiate(data, imports);
        instance.exports._initialize?.();
        if (instance.exports.z42_web_init()) throw new Z42VMError(3, "Component registration failed");
        api = instance.exports;
    })();
    try { await pending; } finally { pending = undefined; }
}

function put(p, value) {
    const v = view();
    if (value == null) return;
    if (typeof value === 'boolean') {
        v.setUint32(p, 3, true);
        v.setUint32(p + 8, +value, true);
    } else if (typeof value === 'bigint' || Number.isSafeInteger(value)) {
        const i = BigInt(value);
        if (BigInt.asIntN(64, i) !== i) throw new Z42VMError(21, 'Integer outside i64 range');
        v.setUint32(p, 1, true);
        v.setBigInt64(p + 8, i, true);
    } else if (typeof value === 'number') {
        v.setUint32(p, 2, true);
        v.setFloat64(p + 8, value, true);
    } else throw new Z42VMError(21, 'Unsupported argument');
}
function get(p) {
    switch (word(p)) {
        case 1: {
            const i = view().getBigInt64(p + 8, true);
            return Number.isSafeInteger(Number(i)) ? Number(i) : i;
        }
        case 2: return view().getFloat64(p + 8, true);
        case 3: return !!word(p + 8);
        default: return null;
    }
}

class Handle {
    constructor(owner, ptr) { this.owner = owner; this.ptr = ptr; }
    free() { this.ptr = 0; }
    checked(owner) {
        if (this.owner !== owner || !this.ptr || !owner.host) throw new Z42VMError(2, 'Invalid handle');
        return this.ptr;
    }
}
export class Z42VMModule extends Handle {}
export class Z42VMEntry extends Handle {}

export class Z42VM {
    // Worker startup requires a turn of the caller's event loop before the
    // synchronous VM can park at its first breakpoint.
    static async create({debug, ...config} = {}) {
        if (debug == null) return new Z42VM(config);
        if (!api) throw new Z42VMError(2, 'Call init() first');
        if (!api.z42_web_breakpoint) throw new Z42VMError(4, 'Relink z42.wasm with --debugger');
        if (config.breakpoints != null || config.onBreakpoint != null)
            throw new Z42VMError(3, 'Remote and local breakpoint options are exclusive');
        const remote = await remoteDebugger(debug);
        try {
            const vm = new Z42VM({...config, ...remote.options});
            vm.closeDebug = remote.close;
            return vm;
        } catch (error) { remote.close(); throw error; }
    }

    constructor(config = {}) {
        if (!api) throw new Z42VMError(2, 'Call init() first');
        if (config.debug != null) throw new Z42VMError(3, 'Use await Z42VM.create({debug, ...})');
        const points = config.breakpoints ?? [];
        if (!Array.isArray(points) || points.some(p => !p || typeof p.file !== 'string' || !p.file ||
            p.file.includes('\0') || !Number.isInteger(p.line) || p.line <= 0 || p.line > 0xffffffff))
            throw new Z42VMError(3, 'Expected breakpoints with a source file and a positive line');
        if (points.length && !api.z42_web_breakpoint)
            throw new Z42VMError(4, 'Relink z42.wasm with --debugger to use breakpoints');
        if (config.onBreakpoint != null && typeof config.onBreakpoint !== 'function')
            throw new Z42VMError(3, 'Expected an onBreakpoint callback');
        this.host = frame(({alloc, text, check}) => {
            const out = alloc(4);
            check(api.z42_web_open(out));
            const host = word(out);
            try {
                for (const p of points) check(api.z42_web_breakpoint(host, text(p.file), p.line), host);
                return host;
            } catch (e) {
                api.z42_host_shutdown(host);
                throw e;
            }
        });
        options = config;
    }
    runApp(name, entry, args = []) {
        frame(({alloc, text, check}) => {
            const argv = alloc(args.length * 4);
            args.forEach((arg, i) => {
                const ptr = text(arg);
                view().setUint32(argv + i * 4, ptr, true);
            });
            check(api.z42_host_run_app(this.host, text(name), text(entry), args.length, argv), this.host);
        });
    }
    loadZbc(data) { return this.loadBytes(data); }
    loadBytes(data, name) {
        return frame(({alloc, copy, text, check}) => {
            const out = alloc(4);
            check(api.z42_host_load_bytes(this.host, text(name), copy(data), data.length, out), this.host);
            return new Z42VMModule(this, word(out));
        });
    }
    resolveEntry(module, name) {
        return frame(({alloc, text, check}) => {
            const out = alloc(4);
            check(api.z42_host_resolve_entry(this.host, module.checked(this), text(name), out), this.host);
            return new Z42VMEntry(this, word(out));
        });
    }
    invoke(entry, args = []) {
        if (!Array.isArray(args)) throw new Z42VMError(21, 'Expected an array');
        return frame(({alloc, check}) => {
            const out = alloc(16), ptr = alloc(args.length * 16);
            args.forEach((arg, i) => put(ptr + 16 * i, arg));
            check(api.z42_host_invoke(entry.checked(this), ptr, args.length, out), this.host);
            return get(out);
        });
    }
    mountFile(path, data) { mountAsset(path, data); }
    evalIn(module, source) {
        mountAsset('/input.z42', encoder.encode(source));
        this.invoke(this.resolveEntry(module, 'Z42.Scripting.evalFromVfs'));
    }
    dispose() {
        if (!this.host) return;
        frame(({check}) => check(api.z42_host_shutdown(this.host)));
        this.host = 0;
        this.closeDebug?.();
        options = undefined;
    }
}

export function mountAsset(path, data) {
    frame(({text, copy, check}) => check(api.z42_web_asset(text(path), copy(data), data.length)));
}
export function readAsset(path) {
    frame(({text, check}) => check(api.z42_web_asset(text(path), 0, 0)));
    const result = asset;
    asset = undefined;
    return result;
}
export function runTestApp(path, entry, libs, args) {
    const dir = path.slice(0, path.lastIndexOf('/') + 1);
    const vm = new Z42VM({fileResolver(name) {
        for (const root of [dir, ...(libs ? [libs.replace(/\/?$/, '/')] : [])]) {
            try { return readAsset(root + name); }
            catch (e) { if (e.status !== 30) throw e; }
        }
        return null;
    }});
    try { vm.runApp(path.slice(dir.length), entry || undefined, args); }
    finally { vm.dispose(); }
}
// The VM blocks synchronously inside debug_stop. Keep socket callbacks on a
// separate Worker so a paused VM never blocks continue or heartbeat delivery.
async function remoteDebugger({transport = 'websocket', port = 4711, token, timeoutMs = 15000}) {
    if (typeof DedicatedWorkerGlobalScope === 'undefined' || !(globalThis instanceof DedicatedWorkerGlobalScope) || !globalThis.crossOriginIsolated)
        throw Error('Run the VM in a cross-origin isolated dedicated Worker');
    if (transport !== 'websocket' || !Number.isInteger(port) || port < 1 || port > 65535 || typeof token !== 'string' || !/^[a-f0-9]{32,128}$/i.test(token)
        || !Number.isInteger(timeoutMs) || timeoutMs < 3000 || timeoutMs > 120000)
        throw Error('Invalid debug options');
    const state = new Int32Array(new SharedArrayBuffer(8));
    const url = new URL(import.meta.url);
    url.searchParams.set('z42-debug-worker', '1');
    const link = new Worker(url, {type: 'module'});
    const breakpoints = await new Promise((resolve, reject) => {
        const timer = setTimeout(fail, timeoutMs);
        function fail() {
            clearTimeout(timer);
            link.terminate();
            reject(Error('Remote debug handshake failed'));
        }
        link.onerror = fail;
        link.onmessage = ({data}) => {
            if (!Array.isArray(data)) return fail();
            clearTimeout(timer);
            resolve(data);
        };
        link.postMessage({port, token, state});
    });
    let id = 0;
    return {
        options: {
            breakpoints,
            onBreakpoint({file, line, column, functionName}) {
                if (Atomics.compareExchange(state, 0, 0, ++id) !== 0) return;
                link.postMessage({id, file, line, column, functionName});
                while (Atomics.load(state, 0) === id) {
                    const beat = Atomics.load(state, 1);
                    if (Atomics.wait(state, 0, id, timeoutMs) === 'timed-out'
                        && beat === Atomics.load(state, 1)) {
                        Atomics.store(state, 0, -1);
                        link.terminate();
                    }
                }
            }
        },
        close() { link.postMessage(null); }
    };
}

function transport({data: {port, token, state}}) {
    const socket = new WebSocket('ws://127.0.0.1:' + port + '/');
    const points = [];
    let ready = false;
    function end() {
        Atomics.store(state, 0, -1);
        Atomics.notify(state, 0);
        if (!ready) self.postMessage(null);
        socket.close();
        self.close();
    }
    socket.onopen = () => socket.send('Z42/1\t' + token);
    socket.onclose = socket.onerror = end;
    socket.onmessage = ({data}) => {
        const [kind, value, file] = data.split('\t');
        if (!ready && kind === 'BREAK') points.push({line: Number(value), file});
        else if (!ready && kind === 'READY') {
            ready = true;
            self.postMessage(points);
        } else if (kind === 'PING') {
            Atomics.add(state, 1, 1);
            socket.send('PONG');
        } else if (kind === 'CONTINUE' && Number(value) > 0) {
            if (Atomics.compareExchange(state, 0, Number(value), 0) === Number(value))
                Atomics.notify(state, 0);
        } else end();
    };
    self.onmessage = ({data}) => {
        if (!data) { socket.send('EXIT'); end(); return; }
        socket.send(['STOP', data.id, data.line, data.column, data.file, data.functionName].join('\t'));
    };
}

if (new URL(import.meta.url).searchParams.get('z42-debug-worker') === '1'
    && typeof DedicatedWorkerGlobalScope !== 'undefined' && globalThis instanceof DedicatedWorkerGlobalScope)
    self.onmessage = transport;
