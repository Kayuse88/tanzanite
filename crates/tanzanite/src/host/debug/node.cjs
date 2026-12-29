// A package runner can start several Node processes. Debug the application,
// keeping the original NODE_OPTIONS for any subprocesses it starts.
const fs = require('node:fs');
const path = require('node:path');
const inspector = require('node:inspector');

const entry = path.basename(process.argv[1] || '');
const preload = path.basename(__filename);
const runner = preload !== 'entry.cjs' &&
    /^(?:npm|npx|(?:npm-cli|npx-cli|pnpm|yarn|yarnpkg|corepack|turbo)(?:[-.].*)?)$/.test(entry);

// Turbo passes the same NODE_OPTIONS to prerequisites and the selected app.
// Only the intended package script may claim the inspector. Leave the preload
// intact in runners and other tasks so it can reach their children.
function selectedScript() {
    if (preload !== 'script.cjs') return true;
    const { task, package: selector } = require('./target.json');
    const { npm_lifecycle_event: event, npm_package_name: name } = process.env;
    // Only literal selectors identify one package. A short name may refer to
    // a scoped package. Let the runner interpret paths, globs and ranges.
    if (selector && name && /^(?:@[\w.-]+\/)?[\w-][\w.-]*$/.test(selector) &&
        !selector.includes('...') && name !== selector && !name.endsWith('/' + selector)) {
        return false;
    }
    if (event === task) return true;
    if (!event) return false;
    // A script may be an alias such as "dev": "pnpm run serve". Match
    // only a single forwarded command, never an earlier step in a chain.
    try {
        const manifest = JSON.parse(fs.readFileSync('package.json', 'utf8'));
        const alias = manifest.scripts?.[task]?.trim();
        return /^(?:pnpm|npm|yarn)(?:\s+run)?\s+([\w:.-]+)$/.exec(alias)?.[1] === event;
    } catch {
        return false;
    }
}

const marker = path.join(__dirname, 'port');
if (!runner && !process.versions.bun && !inspector.url() && selectedScript()) {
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
