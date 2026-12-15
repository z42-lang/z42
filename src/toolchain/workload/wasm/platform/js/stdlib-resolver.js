/** Create a synchronous resolver backed by exact logical file names. */
export function mapResolver(files) {
    return name => files.get(name) ?? null;
}

/** Read named SDK files from Node's local filesystem. */
export async function bundleStdlibNode(baseUrl = new URL('./stdlib/', import.meta.url)) {
    const fs = await import('node:fs');
    return name => {
        try {
            return fs.readFileSync(namedFileUrl(name, baseUrl));
        } catch (error) {
            if (error.code === 'ENOENT') return null;
            throw error;
        }
    };
}

/** The browser preloads the named files because the resolver is synchronous. */
export async function bundleStdlibBrowser(baseUrl) {
    const index = await fetch(new URL('files.json', baseUrl));
    if (!index.ok) throw new Error(`failed to read files.json: HTTP ${index.status}`);
    const names = await index.json();
    const entries = await Promise.all(names.map(async name => {
        const response = await fetch(namedFileUrl(name, baseUrl));
        if (!response.ok) throw new Error(`failed to read ${name}: HTTP ${response.status}`);
        return [name, new Uint8Array(await response.arrayBuffer())];
    }));
    return mapResolver(new Map(entries));
}

/** Fetch an application and its deployed libraries before starting the VM.
 * Generated pages specify whether the runtime configuration is deployed.
 * Standalone callers may omit hasConfig to probe for an optional file.
 */
export async function bundleApplicationBrowser(appUrl, librariesUrl = new URL('./libs/', appUrl), hasConfig) {
    const url = new URL(appUrl);
    const appName = decodeURIComponent(url.pathname.split('/').at(-1));
    if (!appName.endsWith('.zpkg')) throw new Error('expected a packed .zpkg application URL');
    const configName = appName.slice(0, -5) + '.runtimeconfig.toml';
    const configUrl = namedFileUrl(configName, url);
    const [app, config, libraries] = await Promise.all([
        fetch(url),
        hasConfig === false ? null : fetch(configUrl),
        bundleStdlibBrowser(librariesUrl),
    ]);
    if (!app.ok) throw new Error(`failed to read ${appName}: HTTP ${app.status}`);
    if (config && !config.ok && (hasConfig === true || config.status !== 404)) {
        throw new Error(`failed to read ${configName}: HTTP ${config.status}`);
    }
    const appBytes = new Uint8Array(await app.arrayBuffer());
    const configBytes = config?.ok ? new Uint8Array(await config.arrayBuffer()) : null;
    return (name, kind) => {
        if (kind === 3) return name === configName ? configBytes : null;
        return name === appName ? appBytes : libraries(name);
    };
}

function namedFileUrl(name, baseUrl) {
    return new URL(name.split('/').map(encodeURIComponent).join('/'), baseUrl);
}
