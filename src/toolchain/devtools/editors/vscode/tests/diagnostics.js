'use strict';

const assert = require('assert');
const vscode = require('vscode');
const fs = require('fs/promises');
const os = require('os');
const path = require('path');

function waitForDiagnostics(uri, matches) {
    return new Promise((resolve, reject) => {
        const listener = vscode.languages.onDidChangeDiagnostics(check);
        const timeout = setTimeout(() => {
            listener.dispose();
            reject(new Error('Timed out waiting for z42 diagnostics'));
        }, 15000);
        function check() {
            const items = vscode.languages.getDiagnostics(uri).filter(item => item.source === 'z42c');
            if (!matches(items)) return;
            clearTimeout(timeout);
            listener.dispose();
            resolve(items);
        }
        check();
    });
}

async function checkMethodNavigation(call, signature) {
    const root = await fs.mkdtemp(path.join(os.tmpdir(), 'z42 nav+'));
    try {
        const file = name => vscode.Uri.file(path.join(root, name));
        const caller = file('Caller.z42');
        const choices = file('Choices.z42');
        await fs.writeFile(file('z42.toml').fsPath, '[project]\nname="nav"\nversion="0.1.0"\nkind="lib"\n[sources]\ninclude=["*.z42"]\n');
        await fs.writeFile(caller.fsPath, call);
        await fs.writeFile(choices.fsPath, 'class Choices {\n' + signature + 'Pick(int n) { return n; }\n'
            + signature + 'Pick(string s) { return 2; }\n}');
        const document = await vscode.workspace.openTextDocument(caller);
        const editor = await vscode.window.showTextDocument(document);
        const position = new vscode.Position(0, call.indexOf('Pick'));
        const definition = () => vscode.commands.executeCommand('vscode.executeDefinitionProvider', caller, position);
        const [first] = await definition();
        assert.strictEqual(first.uri.fsPath, choices.fsPath);
        assert.ok(first.range.isEqual(new vscode.Range(1, signature.length, 1, signature.length + 4)));
        const refs = await vscode.commands.executeCommand('vscode.executeReferenceProvider', choices, first.range.start);
        assert.ok(refs.some(hit => hit.uri.fsPath === caller.fsPath && hit.range.start.isEqual(position)));
        const argument = call.indexOf('1');
        assert.ok(await editor.edit(edit => edit.replace(new vscode.Range(0, argument, 0, argument + 1), '"one"')));
        const [second] = await definition();
        assert.ok(document.isDirty);
        assert.ok(second.range.isEqual(new vscode.Range(2, signature.length, 2, signature.length + 4)));
        await vscode.commands.executeCommand('workbench.action.revertAndCloseActiveEditor');
    } finally {
        await fs.rm(root, { recursive: true, force: true });
    }
}

// VS Code loads run() via --extensionTestsPath in the real extension host.
exports.run = async function () {
    const document = await vscode.workspace.openTextDocument({
        language: 'z42', content: 'namespace Demo;\r\n/* 😀 */ }'
    });
    const editor = await vscode.window.showTextDocument(document);
    await vscode.extensions.getExtension('z42.z42-lang').activate();
    const [issue] = await waitForDiagnostics(document.uri, items => items.some(item => item.code === 'E0201'));
    assert.strictEqual(issue.range.start.line, 1);
    assert.strictEqual(issue.range.start.character, 9);
    assert.strictEqual(issue.range.end.character, 10);
    assert.strictEqual(issue.severity, vscode.DiagnosticSeverity.Error);
    assert.ok(await editor.edit(edit => edit.replace(issue.range, 'class Fixed {}')));
    await waitForDiagnostics(document.uri, items => items.length === 0);
    assert.ok(document.isUntitled);
    await checkMethodNavigation('int Run() { return Choices.Pick(1); }', '    public static int ');
    await checkMethodNavigation('int Run(Choices c) { return c.Pick(1); }', '    public int ');
    console.log('VS Code live diagnostics and method navigation passed');
};
