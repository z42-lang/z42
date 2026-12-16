// Call in a dedicated Web Worker before constructing the debug WASM host.
// Synchronous XHR holds the callback while the UI and DAP client stay responsive.
export function remoteDebugger(port, token) {
    if (typeof DedicatedWorkerGlobalScope === 'undefined' || !(self instanceof DedicatedWorkerGlobalScope))
        throw Error('Run the z42 VM in a dedicated worker');
    if (!Number.isInteger(port) || port < 1 || port > 65535 || !/^[a-f0-9]{32,128}$/i.test(token))
        throw Error('Invalid debug endpoint');
    function post(route, body = '') {
        const request = new XMLHttpRequest();
        request.open('POST', 'http://127.0.0.1:' + port + '/' + route, false);
        request.setRequestHeader('Authorization', 'Bearer ' + token);
        request.send(body);
        if (request.status !== 200) throw Error('Debug adapter returned ' + request.status);
        return request.responseText;
    }
    const breakpoints = post('breakpoints').split('\n').filter(Boolean).map(row => {
        const [line, file] = row.split('\t');
        return { file, line: Number(line) };
    });
    return {
        options: {
            breakpoints,
            onBreakpoint({ file, line, column, functionName }) {
                post('stop', [line, column, file, functionName].join('\t'));
            }
        },
        close() { post('exit'); }
    };
}
