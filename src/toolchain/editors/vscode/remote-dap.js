'use strict';

// Stdio DAP for hosts exposing the synchronous portable breakpoint callback.
// Each pending /stop response holds just the execution thread that hit it.
const http = require('node:http');
const path = require('node:path');
const { readMessages } = require('./connection');

function session(send) {
    const sources = new Map();
    const stops = new Map();
    let seq = 1, next = 1, nextBreakpoint = 1, root, prefix, token, origin, server;
    let initialized = false, configured = false, connected = false;
    let lineOffset = 0, columnOffset = 0;
    const event = (event, body = {}) => send({ seq: seq++, type: 'event', event, body });
    function resume(id) {
        const stop = stops.get(id);
        if (!stop) return;
        stops.delete(id);
        stop.response.end('continue');
        event('thread', { reason: 'exited', threadId: id });
    }
    function close() {
        for (const id of stops.keys()) resume(id);
        server?.close();
        server?.closeAllConnections();
        server = undefined;
    }
    async function handle(req, res) {
        res.setHeader('Cache-Control', 'no-store');
        res.setHeader('Connection', 'close');
        const reject = code => res.writeHead(code).end();
        if (req.headers.origin !== undefined) {
            if (!origin || req.headers.origin !== origin) return reject(403);
            res.setHeader('Access-Control-Allow-Origin', origin);
            res.setHeader('Access-Control-Allow-Headers', 'Authorization, Content-Type');
            res.setHeader('Access-Control-Allow-Methods', 'POST');
            if (req.method === 'OPTIONS') return reject(204);
        }
        if (req.method !== 'POST' || req.headers.authorization !== 'Bearer ' + token) return reject(403);
        if (!configured) return reject(409);
        const chunks = [];
        let size = 0;
        for await (const chunk of req) {
            size += chunk.length;
            if (size > 65536) return reject(413);
            chunks.push(chunk);
        }
        if (req.url === '/breakpoints' && !connected) {
            connected = true;
            const rows = [];
            for (const [file, source] of sources) {
                for (const line of source.lines.keys()) rows.push(line + '\t' + file + '\n');
            }
            const body = rows.join('');
            res.setHeader('Content-Length', Buffer.byteLength(body));
            return res.end(body);
        }
        if (!connected) return reject(409);
        if (req.url === '/exit') {
            res.end();
            for (const id of stops.keys()) resume(id);
            event('terminated');
            server?.close();
            return;
        }
        if (req.url !== '/stop') return reject(404);
        const [line, column, file, name] = Buffer.concat(chunks).toString().split('\t');
        const source = sources.get(file);
        if (!source?.lines.has(Number(line)) || !Number.isSafeInteger(+column) || +column < 0 || !name)
            return reject(400);
        const id = next++;
        const frame = { id, name, line: +line - lineOffset, column: Math.max(0, +column - columnOffset),
            source: { name: path.basename(source.path), path: source.path } };
        const point = source.lines.get(+line);
        if (!point.verified) {
            point.verified = true;
            event('breakpoint', { reason: 'changed', breakpoint: { ...point, source: frame.source, line: frame.line } });
        }
        stops.set(id, { frame, response: res });
        res.on('close', () => {
            if (stops.delete(id)) {
                event('continued', { threadId: id, allThreadsContinued: false });
                event('thread', { reason: 'exited', threadId: id });
            }
        });
        event('thread', { reason: 'started', threadId: id });
        event('stopped', { reason: 'breakpoint', threadId: id, hitBreakpointIds: [point.id], allThreadsStopped: false });
    }
    function bind(a) {
        if (!initialized || server || typeof a.sourceRoot !== 'string' || !path.isAbsolute(a.sourceRoot) ||
            !/^[\w.-]+$/.test(a.packageName || '') || !/^[a-f0-9]{32,128}$/i.test(a.token || '') ||
            !Number.isInteger(a.port) || a.port < 1 || a.port > 65535)
            throw Error('Expected initialize, absolute sourceRoot, packageName, port and a random hex token (32–128 digits)');
        if (a.browserOrigin && (!/^https?:/.test(a.browserOrigin) || new URL(a.browserOrigin).origin !== a.browserOrigin))
            throw Error('Expected an exact browser origin');
        root = path.resolve(a.sourceRoot);
        prefix = a.packageName + ':/';
        token = a.token;
        origin = a.browserOrigin;
        server = http.createServer((req, res) => handle(req, res).catch(() => res.destroy()));
        return new Promise((resolve, reject) => {
            server.once('error', error => { server = undefined; reject(error); });
            server.listen(a.port, '127.0.0.1', () => resolve({}));
        });
    }
    function setBreakpoints(a) {
        if (!server || connected) throw Error('Configure breakpoints before loading the target');
        const full = path.resolve(root, a.source.path);
        const relative = path.relative(root, full);
        if (!relative || relative.startsWith('..' + path.sep) || relative === '..' ||
            path.isAbsolute(relative) || /[\r\n\t]/.test(relative)) throw Error('Invalid source path');
        const file = prefix + relative.split(path.sep).join('/');
        const lines = new Map();
        const breakpoints = (a.breakpoints || []).map(b => {
            const line = b.line + lineOffset;
            if (!Number.isInteger(line) || line < 1 || line > 0xffffffff ||
                b.condition || b.hitCondition || b.logMessage || a.sourceModified)
                return { verified: false, message: 'Expected an unconditional source line' };
            if (!lines.has(line)) lines.set(line, { id: nextBreakpoint++, verified: false });
            return { id: lines.get(line).id, verified: false, line: b.line, message: 'Pending target callback' };
        });
        sources.set(file, { lines, path: full });
        return { breakpoints };
    }
    async function dispatch(command, a) {
        switch (command) {
        case 'initialize':
            if (initialized) throw Error('Already initialized');
            initialized = true;
            lineOffset = Number(a.linesStartAt1 === false);
            columnOffset = Number(a.columnsStartAt1 === false);
            return { supportsConfigurationDoneRequest: true, supportsSingleThreadExecutionRequests: true };
        case 'attach': return bind(a);
        case 'setBreakpoints': return setBreakpoints(a);
        case 'setExceptionBreakpoints': return { breakpoints: [] };
        case 'configurationDone':
            if (!server) throw Error('Attach first');
            configured = true;
            return {};
        case 'threads': return { threads: [...stops.keys()].map(id => ({ id, name: 'Paused callback ' + id })) };
        case 'stackTrace': {
            const stop = stops.get(a.threadId);
            if (!stop) throw Error('Thread is not stopped');
            return { stackFrames: a.startFrame > 0 ? [] : [stop.frame], totalFrames: 1 };
        }
        case 'scopes': return { scopes: [] };
        case 'continue':
            if (!stops.has(a.threadId)) throw Error('Thread is not stopped');
            if (a.singleThread) resume(a.threadId);
            else for (const id of stops.keys()) resume(id);
            return { allThreadsContinued: !a.singleThread };
        case 'disconnect': close(); return {};
        default: throw Error('Unsupported portable debug request: ' + command);
        }
    }
    async function request(message) {
        const { command, arguments: args = {} } = message;
        const reply = { type: 'response', request_seq: message.seq, command };
        try {
            const body = await dispatch(command, args);
            send({ ...reply, seq: seq++, success: true, body });
            if (command === 'attach') event('initialized');
            if (command === 'disconnect') event('terminated');
        } catch (e) {
            send({ ...reply, seq: seq++, success: false, message: e.message });
        }
    }
    return { request, close };
}

if (require.main === module) {
    const adapter = session(message => {
        const json = JSON.stringify(message);
        process.stdout.write('Content-Length: ' + Buffer.byteLength(json) + '\r\n\r\n' + json);
    });
    let pending = Promise.resolve();
    readMessages(process.stdin, message => {
        if (message.type === 'request') pending = pending.then(() => adapter.request(message));
    }, () => process.stdin.destroy());
    process.stdin.on('close', () => pending.finally(adapter.close));
}
module.exports = { session };
