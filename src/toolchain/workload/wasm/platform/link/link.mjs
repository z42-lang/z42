// node link.mjs <native archive directory> <output.wasm> [--profiler] [--debugger]
import {execFileSync} from 'node:child_process';
import {mkdtempSync, rmSync} from 'node:fs';
import {join} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';

const [native, output, ...flags] = process.argv.slice(2);
const components = ['profiler', 'debugger'].filter(c => flags.includes('--' + c));
const debug = components.includes('debugger');
if (!native || !output || components.length !== flags.length)
    throw Error('node link.mjs <native> <output.wasm> [--profiler] [--debugger]');
const rust = key => execFileSync('rustc', ['--print', key], {encoding:'utf8'}).trim();
const root = rust('sysroot');
const lld = join(root, 'lib/rustlib', rust('host-tuple'), 'bin',
    process.platform === 'win32' ? 'rust-lld.exe' : 'rust-lld');
const work = mkdtempSync(join(tmpdir(), 'z42-link-'));
const symbols = ['web_init', 'web_open', 'web_alloc', 'web_free', 'web_asset',
    'host_initialize', 'host_load_bytes', 'host_resolve_entry', 'host_invoke',
    'host_last_error', 'host_run_app', 'host_shutdown', 'file_write',
    'host_set_stdout_sink', 'host_set_stderr_sink'];
if (debug) symbols.push('web_breakpoint');
try {
    const obj = join(work, 'components.o');
    execFileSync('rustc', ['--edition=2021', '--crate-type=lib', '--target=wasm32-unknown-unknown',
        '--emit=obj', '-Cpanic=abort', ...components.flatMap(c => ['--cfg', c]),
        fileURLToPath(new URL('components.rs', import.meta.url)), '-o', obj], {stdio:'inherit'});
    const lib = name => join(native, debug && (name === '' || name === '_debugger') ? 'debug' : '',
        'libz42' + name + '.a');
    execFileSync(lld, ['-flavor', 'wasm', '--no-entry', '--export-memory', '--strip-all',
        '-z', 'stack-size=16777216', ...symbols.map(s => '--export=z42_' + s),
        obj, lib('_compression'), ...components.map(c => lib('_' + c)),
        lib(''), '-o', output],
        {stdio:'inherit', env:process.platform === 'darwin'
            ? {...process.env, DYLD_LIBRARY_PATH:join(root, 'lib')} : process.env});
} finally { rmSync(work, {recursive:true, force:true}); }
