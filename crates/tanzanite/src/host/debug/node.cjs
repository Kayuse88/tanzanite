// A package runner can start several Node processes. Debug the application,
// keeping the original NODE_OPTIONS for any subprocesses it starts.
const fs = require('node:fs');
const path = require('node:path');
const inspector = require('node:inspector');

const entry = path.basename(process.argv[1] || '');
const runner = path.basename(__filename) === 'runner.cjs' &&
    /^(?:npm-cli|npx-cli|pnpm|yarn|yarnpkg|corepack|turbo)(?:[-.].*)?$/.test(entry);
const marker = path.join(__dirname, 'port');
if (!runner && !process.versions.bun && !inspector.url()) {
    // Remove only the option added by this launch. Don't pass the preload on
    // to worker threads, forked children or nested package managers.
    const prefix = '--require=' + JSON.stringify(__filename);
    const options = process.env.NODE_OPTIONS || '';
    if (options.startsWith(prefix)) {
        const original = options.slice(prefix.length).trimStart();
        if (original) process.env.NODE_OPTIONS = original;
        else delete process.env.NODE_OPTIONS;
    }
    let file;
    try {
        file = fs.openSync(marker, 'wx', 0o600);
    } catch (error) {
        if (error.code !== 'EEXIST') throw error;
    }
    if (file !== undefined) {
        try {
            inspector.open(0, '127.0.0.1');
            fs.writeFileSync(file, new URL(inspector.url()).port);
        } finally {
            fs.closeSync(file);
        }
        inspector.waitForDebugger();
    }
}
