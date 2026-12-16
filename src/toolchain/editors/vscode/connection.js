'use strict';

const { spawn } = require('child_process');

// The readable stream buffers partial bodies. Content-Length counts bytes.
function readMessages(stream, receive, fail) {
    let header = '';
    let length = null;
    stream.on('readable', () => {
        try {
            for (;;) {
                if (length === null) {
                    const byte = stream.read(1);
                    if (byte === null) return;
                    header += String.fromCharCode(byte[0]);
                    if (header.length > 8192) throw new Error('protocol header too large');
                    if (!header.endsWith('\r\n\r\n')) continue;
                    const field = /^Content-Length:[ \t]*(\d+)[ \t]*\r?$/im.exec(header);
                    length = field ? Number(field[1]) : 0;
                    if (length < 1 || length > 64 * 1024 * 1024) throw new Error('Invalid protocol message size');
                    header = '';
                }
                const body = stream.read(length);
                if (body === null) return;
                length = null;
                receive(JSON.parse(body.toString('utf8')));
            }
        } catch (error) {
            fail(error);
        }
    });
}

function connect(executable, cwd, output, onNotification, onFailure) {
    const child = spawn(executable, ['lsp'], { cwd, windowsHide: true, stdio: 'pipe' });
    const pending = new Map();
    let nextId = 1;
    let closed = false;
    let stopping = false;

    function fail(error) {
        if (closed) return;
        closed = true;
        for (const request of pending.values()) request.reject(error);
        pending.clear();
        child.kill();
        if (!stopping) onFailure(error);
    }

    function send(message) {
        if (closed) return;
        const json = JSON.stringify({ jsonrpc: '2.0', ...message });
        child.stdin.write('Content-Length: ' + Buffer.byteLength(json) + '\r\n\r\n' + json);
    }

    function request(method, params, timeout) {
        if (closed) return Promise.reject(new Error('z42d has exited'));
        const id = nextId++;
        let timer;
        return new Promise((resolve, reject) => {
            timer = setTimeout(() => {
                pending.delete(id);
                reject(new Error(method + ' timed out'));
            }, timeout);
            pending.set(id, { resolve, reject });
            send({ id, method, params });
        }).finally(() => clearTimeout(timer));
    }

    readMessages(child.stdout, message => {
        if (message.method) {
            onNotification(message.method, message.params);
            return;
        }
        const reply = pending.get(message.id);
        if (!reply) return;
        pending.delete(message.id);
        if (message.error) reply.reject(new Error(message.error.message));
        else reply.resolve(message.result);
    }, fail);
    child.stderr.setEncoding('utf8').on('data', text => output.append(text));
    child.on('error', fail);
    child.stdin.on('error', fail);
    child.on('close', code => fail(new Error('z42d exited (' + code + ')')));

    return {
        request,
        notify(method, params) { send({ method, params }); },
        async stop() {
            if (stopping || closed) return;
            stopping = true;
            try {
                await request('shutdown', null, 2000);
                send({ method: 'exit' });
                child.stdin.end();
            } catch (error) {
                fail(error);
            }
        }
    };
}

module.exports = { connect, readMessages };
