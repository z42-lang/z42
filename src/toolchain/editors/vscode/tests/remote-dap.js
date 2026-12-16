'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const net = require('node:net');
const { once } = require('node:events');
const { session } = require('../remote-dap');

test('attach, authorize, stop two callbacks, continue one, release on disconnect', { timeout: 8000 }, async t => {
    const probe = net.createServer().listen(0, '127.0.0.1');
    await once(probe, 'listening');
    const port = probe.address().port;
    await new Promise(resolve => probe.close(resolve));
    const token = 'ab'.repeat(24);
    const messages = [];
    const adapter = session(m => messages.push(m));
    t.after(adapter.close);
    let seq = 0;
    async function request(command, args = {}, success = true) {
        await adapter.request({ seq: ++seq, command, arguments: args });
        const reply = messages.find(m => m.request_seq === seq);
        assert.equal(reply.success, success, reply.message);
        return reply.body;
    }
    const post = (route, body, key = token, origin = {}) => fetch('http://127.0.0.1:' + port + route, {
        method: 'POST', headers: { Authorization: 'Bearer ' + key, ...origin }, body
    });
    await request('initialize', { linesStartAt1: false });
    await request('attach', { port, token, sourceRoot: process.cwd(), packageName: 'demo',
        browserOrigin: 'http://localhost:4321' });
    const points = { source: { path: '测试.z42' }, breakpoints: [{ line: 2 }] };
    const pendingPoint = (await request('setBreakpoints', points)).breakpoints[0];
    assert.equal(pendingPoint.verified, false);
    await request('configurationDone');
    assert.equal((await post('/breakpoints', '', 'bad')).status, 403);
    assert.equal((await post('/breakpoints', '', token, { Origin: 'https://example.org' })).status, 403);
    const bindings = await post('/breakpoints', '', token, { Origin: 'http://localhost:4321' });
    assert.equal(bindings.headers.get('access-control-allow-origin'), 'http://localhost:4321');
    assert.equal(await bindings.text(), '3\tdemo:/测试.z42\n');
    await request('setBreakpoints', points, false);
    const pending = [];
    for (const name of ['First', 'Second']) {
        pending.push(post('/stop', '3\t5\tdemo:/测试.z42\t' + name));
        while (messages.filter(m => m.event === 'stopped').length < pending.length)
            await new Promise(resolve => setTimeout(resolve, 5));
    }
    const verified = messages.filter(m => m.event === 'breakpoint');
    assert.equal(verified.length, 1);
    assert.equal(verified[0].body.breakpoint.id, pendingPoint.id);
    assert.equal(verified[0].body.breakpoint.verified, true);
    assert.equal((await request('threads')).threads.length, 2);
    const { stackFrames } = await request('stackTrace', { threadId: 2 });
    assert.equal(stackFrames[0].name, 'Second');
    assert.equal(stackFrames[0].line, 2);
    await request('continue', { threadId: 1, singleThread: true });
    assert.equal(await (await pending[0]).text(), 'continue');
    await request('stackTrace', { threadId: 1 }, false);
    assert.equal((await request('threads')).threads.length, 1);
    await request('disconnect');
    assert.equal(await (await pending[1]).text(), 'continue');
});
