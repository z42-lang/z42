'use strict';

const vscode = require('vscode');
const path = require('path');
const { connect } = require('./connection');

let server;

async function showTasks() {
    const session = vscode.debug.activeDebugSession;
    if (!vscode.workspace.isTrusted || session?.type !== 'z42' || session.configuration.request !== 'launch') {
        return vscode.window.showInformationMessage('Start a local z42 debug session to inspect tasks.');
    }
    const { tasks, truncated } = await session.customRequest('z42/tasks');
    if (!tasks.length) return vscode.window.showInformationMessage('No tasks are registered.');
    return vscode.window.showQuickPick(tasks.map(task => ({
        label: 'Task ' + task.id,
        description: task.state + (task.cancelRequested ? ' (cancel requested)' : ''),
        detail: 'Scope ' + task.scopeId + ' · Waiters ' + task.waiters,
    })), { title: truncated ? 'z42 tasks (partial snapshot)' : 'z42 tasks', matchOnDescription: true });
}

function activate(context) {
    context.subscriptions.push(vscode.commands.registerCommand('z42.showTasks', showTasks));
    context.subscriptions.push(vscode.debug.registerDebugAdapterDescriptorFactory('z42', {
        createDebugAdapterDescriptor(session) {
            if (!vscode.workspace.isTrusted) throw new Error('z42 debugging requires a trusted workspace.');
            if (session.configuration.request === 'attach') {
                return new vscode.DebugAdapterExecutable(process.execPath,
                    [context.asAbsolutePath('remote-dap.js')], { env: { ELECTRON_RUN_AS_NODE: '1' } });
            }
            const folder = session.workspaceFolder && session.workspaceFolder.uri;
            const executable = vscode.workspace.getConfiguration('z42', folder).get('serverPath', 'z42d');
            return new vscode.DebugAdapterExecutable(executable, ['dbg', '--dap']);
        }
    }));
    if (vscode.workspace.isTrusted) return start(context);
    context.subscriptions.push(vscode.workspace.onDidGrantWorkspaceTrust(() => start(context)));
}

async function start(context) {
    const diagnostics = vscode.languages.createDiagnosticCollection('z42');
    const output = vscode.window.createOutputChannel('z42');
    const open = new Map();
    let active = true;
    let revision = 0;
    context.subscriptions.push(diagnostics, output, {
        dispose() {
            active = false;
            for (const entry of open.values()) clearTimeout(entry.timer);
            open.clear();
        }
    });
    const executable = vscode.workspace.getConfiguration('z42').get('serverPath');
    server = connect(executable, context.extensionPath, output, (method, params) => {
        if (!active || method !== 'textDocument/publishDiagnostics') return;
        const entry = open.get(params.uri);
        if (!entry || params.version !== entry.document.version) return;
        const severity = [undefined, vscode.DiagnosticSeverity.Error, vscode.DiagnosticSeverity.Warning,
            vscode.DiagnosticSeverity.Information, vscode.DiagnosticSeverity.Hint];
        const items = params.diagnostics.map(item => {
            const { start, end } = item.range;
            const range = new vscode.Range(start.line, start.character, end.line, end.character);
            const diag = new vscode.Diagnostic(range, item.message, severity[item.severity]);
            diag.source = item.source;
            diag.code = item.code;
            return diag;
        });
        diagnostics.set(entry.document.uri, items);
    }, error => {
        if (!active) return;
        active = false;
        diagnostics.clear();
        output.appendLine(String(error));
        vscode.window.showWarningMessage('z42 diagnostics unavailable. Check z42.serverPath and the z42 output channel.');
    });
    let capabilities;
    try {
        const info = await server.request('initialize', {
            processId: process.pid, rootUri: null, capabilities: {}
        }, 10000);
        capabilities = info.capabilities;
        const sync = capabilities.textDocumentSync;
        if (!sync || !sync.openClose || sync.change !== 1) {
            vscode.window.showWarningMessage('Update the z42 SDK to enable live diagnostics.');
            await server.stop();
            return;
        }
    } catch (error) {
        output.appendLine(String(error));
        await server.stop();
        return;
    }
    server.notify('initialized', {});
    function didOpen(document) {
        const uri = document.uri.toString();
        if (!active || document.languageId !== 'z42' || open.has(uri)) return;
        revision++;
        open.set(uri, { document, timer: undefined });
        server.notify('textDocument/didOpen', {
            textDocument: { uri, languageId: 'z42', version: document.version, text: document.getText() }
        });
    }
    function flush(entry) {
        if (entry.timer === undefined) return;
        clearTimeout(entry.timer);
        entry.timer = undefined;
        const document = entry.document;
        server.notify('textDocument/didChange', {
            textDocument: { uri: document.uri.toString(), version: document.version },
            contentChanges: [{ text: document.getText() }]
        });
    }
    async function locations(method, document, position, extra, token) {
        if (!active || token.isCancellationRequested) return [];
        const snapshot = revision;
        for (const entry of open.values()) flush(entry);
        const manifest = vscode.workspace.getConfiguration('z42', document.uri).get('projectManifest');
        const folder = vscode.workspace.getWorkspaceFolder(document.uri);
        const hits = await server.request(method, {
            ...(manifest ? { z42Manifest: path.resolve(folder ? folder.uri.fsPath : path.dirname(document.uri.fsPath), manifest) } : {}),
            textDocument: { uri: document.uri.toString() },
            position: { line: position.line, character: position.character }, ...extra
        }, 60000);
        if (revision !== snapshot || token.isCancellationRequested) return [];
        return (hits || []).map(({ uri, range: { start, end } }) =>
            new vscode.Location(vscode.Uri.parse(uri), new vscode.Range(start.line, start.character, end.line, end.character)));
    }
    const selector = { language: 'z42', scheme: 'file' };
    if (capabilities.definitionProvider) {
        context.subscriptions.push(vscode.languages.registerDefinitionProvider(selector, {
            provideDefinition: (doc, pos, token) => locations('textDocument/definition', doc, pos, {}, token)
        }));
    }
    if (capabilities.referencesProvider) {
        context.subscriptions.push(vscode.languages.registerReferenceProvider(selector, {
            provideReferences: (doc, pos, context, token) =>
                locations('textDocument/references', doc, pos, { context }, token)
        }));
    }
    context.subscriptions.push(vscode.workspace.onDidOpenTextDocument(didOpen),
        vscode.workspace.onDidChangeTextDocument(({ document, contentChanges }) => {
            const uri = document.uri.toString();
            const entry = open.get(uri);
            if (!active || !entry || !contentChanges.length) return;
            revision++;
            clearTimeout(entry.timer);
            entry.timer = setTimeout(() => flush(entry), 150);
        }),
        vscode.workspace.onDidCloseTextDocument(document => {
            const uri = document.uri.toString();
            const entry = open.get(uri);
            if (!entry) return;
            revision++;
            clearTimeout(entry.timer);
            open.delete(uri);
            diagnostics.delete(document.uri);
            server.notify('textDocument/didClose', { textDocument: { uri } });
        }));
    vscode.workspace.textDocuments.forEach(didOpen);
}

function deactivate() { return server && server.stop(); }

module.exports = { activate, deactivate };
