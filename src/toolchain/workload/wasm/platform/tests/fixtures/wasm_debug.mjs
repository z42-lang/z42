// Execute the actual exported linker against the packaged SDK archives.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';

const [pkg, linker, probe, work, ...backend] = process.argv.slice(2);
const native = join(pkg, 'native');
const binding = pathToFileURL(join(pkg, 'pkg-web/z42.js'));
const app = readFileSync(probe);
const breakpoints = [{file: 'engine:/source.z42', line: 9}];
const fileResolver = name => {
    try { return readFileSync(join(pkg, 'libs', name)); }
    catch (e) { if (e.code !== 'ENOENT') throw e; return null; }
};
for (const flags of [[], ['--profiler'], ['--debugger'], ['--profiler', '--debugger'],
    ['--interp'], ['--interp', '--debugger', '--profiler']]) {
    const debug = flags.includes('--debugger');
    const profiler = flags.includes('--profiler');
    const output = join(work, 'linked.wasm');
    execFileSync(process.execPath, [linker, native, output, ...flags, ...backend], {stdio: 'inherit'});
    const bytes = readFileSync(output);
    const module = new WebAssembly.Module(bytes);
    assert.equal(WebAssembly.Module.exports(module).some(e => e.name === 'z42_web_breakpoint'), debug);
    assert.equal(WebAssembly.Module.imports(module).some(e => e.name === 'debug_stop'), debug);
    const {default: init, Z42VM} = await import(binding.href + '?' + flags.join(','));
    await init(bytes);
    // Only debug builds reach the optional module's Worker check in Node.
    await assert.rejects(Z42VM.create({debug: {}}), debug ? /dedicated Worker/ : /--debugger/);
    const plain = await Z42VM.create({fileResolver});
    plain.dispose();
    assert.throws(() => new Z42VM({breakpoints: [{file: 'a', line: 0}]}), /positive line/);
    if (!debug) assert.throws(() => new Z42VM({breakpoints}), /--debugger/);
    const stops = [];
    const vm = new Z42VM({fileResolver, breakpoints: debug ? breakpoints : [], onBreakpoint: p => stops.push(p)});
    try {
        const m = vm.loadBytes(app, 'engine.zpkg');
        const invoke = (name, args) => vm.invoke(vm.resolveEntry(m, 'EngineComponentProbe.' + name), args);
        assert.equal(invoke('Echo', [40]), 41);
        assert.equal(stops.length, debug ? 1 : 0);
        if (debug) {
            assert.equal(stops[0].file, breakpoints[0].file);
            assert.equal(stops[0].line, 9);
            assert.match(stops[0].functionName, /EngineComponentProbe\.Echo/);
        }
        if (profiler) assert.equal(invoke('HeapInspection', []), 42);
        else assert.throws(() => invoke('HeapInspection', []), /profiler/);
    } finally { vm.dispose(); }
    console.log('Wasm relink', flags.join(' ') || 'default', bytes.length, 'bytes');
}
