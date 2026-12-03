'use strict';

const assert = require('assert');
const vscode = require('vscode');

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
    console.log('VS Code live diagnostics passed');
};
