// node link.mjs <native archive directory> <output.wasm> [--interp] [--profiler] [--debugger] [--emcc]
import {execFileSync} from 'node:child_process';
import {existsSync, mkdtempSync, readFileSync, renameSync, rmSync} from 'node:fs';
import {homedir} from 'node:os';
import {dirname, join, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {createHash} from 'node:crypto';
import {readdirSync, writeFileSync} from 'node:fs';

const [native, output, ...flags] = process.argv.slice(2);
const requested = ['interp', 'profiler', 'debugger'].filter(c => flags.includes('--' + c));
const emcc = flags.includes('--emcc');
if (!native || !output || requested.length + Number(emcc) !== flags.length)
    throw Error('node link.mjs <native> <output.wasm> [--interp] [--profiler] [--debugger] [--emcc]');
const components = ['interp', ...requested.filter(c => c !== 'interp')];
const debug = components.includes('debugger');
const work = mkdtempSync(join(dirname(resolve(output)), '.z42-link-'));
const symbols = ['web_init', 'web_open', 'web_alloc', 'web_free', 'web_asset',
    'host_initialize', 'host_load_bytes', 'host_resolve_entry', 'host_invoke',
    'host_last_error', 'host_run_app', 'host_shutdown', 'host_file_write',
    'host_set_stdout_sink', 'host_set_stderr_sink'];
if (debug) symbols.push('web_breakpoint');
const lib = name => join(native, 'libz42' + name + '.a');
const archives = [lib('_compression'), ...components.map(c => lib('_' + c)), lib('')];
const out = join(work, 'z42.wasm');

function linkRust() {
    const rust = key => execFileSync('rustc', ['--print', key], {encoding:'utf8'}).trim();
    const root = rust('sysroot');
    const lld = join(root, 'lib/rustlib', rust('host-tuple'), 'bin',
        process.platform === 'win32' ? 'rust-lld.exe' : 'rust-lld');
    const obj = join(work, 'components.o');
    execFileSync('rustc', ['--edition=2021', '--crate-type=lib', '--target=wasm32-unknown-unknown',
        '--emit=obj', '-Cpanic=abort', ...components.flatMap(c => ['--cfg', c]),
        fileURLToPath(new URL('components.rs', import.meta.url)), '-o', obj], {stdio:'inherit'});
    execFileSync(lld, ['-flavor', 'wasm', '--no-entry', '--export-memory', '--strip-all',
        '-z', 'stack-size=16777216', ...symbols.map(s => '--export=z42_' + s),
        obj, ...archives, '-o', out],
        {stdio:'inherit', env:process.platform === 'darwin'
            ? {...process.env, DYLD_LIBRARY_PATH:join(root, 'lib')} : process.env});
}

function compiler() {
    const os = {darwin:'macos', win32:'windows', linux:'linux'}[process.platform];
    const home = process.env.Z42_HOME || join(homedir(), '.z42');
    const root = process.env.Z42_EMSCRIPTEN_ROOT || join(home, 'toolchains/emscripten/4.0.15', os + '-' + process.arch);
    if (process.env.Z42_EMSCRIPTEN_ROOT || (!process.env.EMSDK && existsSync(join(root, '.z42-sha256')))) {
        const env = {...process.env, EM_CONFIG:resolve(root, 'emscripten_config'), EM_NODE_JS:process.execPath};
        for (const key of ['EM_CACHE', 'EM_LLVM_ROOT', 'EM_BINARYEN_ROOT']) delete env[key];
        return [process.platform === 'win32' ? 'python' : 'python3', [resolve(root, 'emscripten/emcc.py')], env];
    }
    if (process.platform === 'win32') {
        if (!process.env.EMSDK) throw Error('Activate emsdk before using --emcc');
        return ['python', [join(process.env.EMSDK, 'upstream/emscripten/emcc.py')], process.env];
    }
    return ['emcc', [], process.env];
}

function linkC([exe, prefix, env]) {
    const args = [fileURLToPath(new URL('components.c', import.meta.url)), '-I' + join(native, 'include'),
        '-Oz', '--no-entry', '-sSTACK_SIZE=16777216', '-sINITIAL_MEMORY=33554432', '-sALLOW_MEMORY_GROWTH=1',
        ...symbols.map(s => '-Wl,--export=z42_' + s),
        ...components.map(c => '-DZ42_LINK_' + c.toUpperCase()), ...archives, '-o', out];
    execFileSync(exe, [...prefix, ...args], {stdio:'inherit', env});
}

function digest(file) {
    return createHash('sha256').update(readFileSync(file)).digest('hex');
}

function cacheKey([exe, prefix, env]) {
    const version = execFileSync(exe, [...prefix, '--version'], {env, encoding:'utf8'});
    const include = join(native, 'include');
    const headers = readdirSync(include).filter(f => f.endsWith('.h')).sort();
    const inputs = [new URL(import.meta.url), new URL('components.c', import.meta.url),
        ...headers.map(f => join(include, f)), ...archives];
    return createHash('sha256').update(JSON.stringify([exe, prefix, version, components,
        headers, inputs.map(digest)])).digest('hex');
}

function cached(key) {
    try { return readFileSync(output + '.sha256', 'utf8') === key + ' ' + digest(output); }
    catch (e) { if (e.code !== 'ENOENT') throw e; return false; }
}

try {
    const tool = emcc && compiler();
    const key = emcc && process.env.Z42_WASM_LINK_CACHE === '1' && cacheKey(tool);
    const hit = key && cached(key);
    if (!hit) {
        if (emcc) linkC(tool);
        else linkRust();
    }
    const module = new WebAssembly.Module(readFileSync(hit ? output : out));
    const exports = new Set(WebAssembly.Module.exports(module).map(x => x.name));
    const allowed = new Set(['resolve', 'receive', 'stderr', 'stdout', 'wall_ms', 'random_fill']);
    if (debug) allowed.add('debug_stop');
    const imports = WebAssembly.Module.imports(module);
    if (!exports.has('memory') || !symbols.every(s => exports.has('z42_' + s))
        || exports.has('z42_web_breakpoint') !== debug
        || imports.some(x => x.module !== 'z42' || x.kind !== 'function' || !allowed.has(x.name))
        || imports.some(x => x.name === 'debug_stop') !== debug)
        throw Error('Module imports or exports do not match the selected z42 Web host');
    if (!hit) {
        if (key) writeFileSync(out + '.sha256', key + ' ' + digest(out));
        renameSync(out, output);
        if (key) renameSync(out + '.sha256', output + '.sha256');
    }
} finally { rmSync(work, {recursive:true, force:true}); }
