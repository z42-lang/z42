// The VM blocks synchronously inside debug_stop. Keep socket callbacks on a
// separate Worker so a paused VM never blocks continue or heartbeat delivery.
export async function remoteDebugger({transport = 'websocket', port = 4711, token, timeoutMs = 15000}) {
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
