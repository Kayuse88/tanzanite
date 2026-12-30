const assert = require('node:assert/strict')
const test = require('node:test')
const releaseNotes = require('./release_notes.cjs')

const url = 'https://github.com/Kayuse88/tanzanite'
const pr = { number: 42, html_url: `${url}/pull/42`, user: { login: 'dev', html_url: 'https://github.com/dev' } }

function render(messages, options = {}) {
  const log = messages.map((message, i) => `abcde${i}123\0${message}\n\0`).join('')
  return releaseNotes({ log, url, findPull: () => undefined, ...options })
}

test('a release summary leads plain scoped lists with upgrade guidance and a comparison', async () => {
  const notes = await render([
    'feat(cli): show resource ports',
    'feat(host)!: split the runtime features.\n\nBREAKING CHANGE: Enable the feature\n  your Host uses.\nSigned-off-by: dev',
    'chore(release): bump workspace to 1.0.0\n\nRelease-summary: Choose a runtime and inspect ports from the CLI.',
  ], { previous: 'v0.9.0', target: 'v1.0.0' })

  assert.equal(notes, `**Choose a runtime and inspect ports from the CLI.**

### Breaking changes

- **Split the runtime features.** Enable the feature your Host uses. ([abcde11](${url}/commit/abcde1123))

### CLI

- Show resource ports ([abcde01](${url}/commit/abcde0123))

[Full changelog](${url}/compare/v0.9.0...v1.0.0)`)
})

test('a breaking entry wins for a merged PR and counts only once', async () => {
  const notes = await render([
    'fix(cli): keep old defaults (#42)',
    'Merge pull request #42 from dev/cli\r\n\r\nfeat(cli)!: change the default runtime',
    'fix: restore the log view',
  ], { findPull: id => id === 'abcde2123' ? undefined : pr })

  assert.equal(notes, `**This release includes 1 bug fix and 1 breaking change.**

### Breaking changes

- Change the default runtime ([#42](${pr.html_url}), [@dev](${pr.user.html_url}))

### General

- Restore the log view ([abcde21](${url}/commit/abcde2123))`)
})

test('only breaking refactors appear, including those marked by a footer alone', async () => {
  const notes = await render([
    'refactor(host): clean up internal names',
    'refactor(host): rename wait_for\n\nBREAKING-CHANGE: Call wait instead.',
    'fix(cli): keep the active profile',
    'fix(debug): reconnect on restart',
  ])
  assert.match(notes, /2 bug fixes and 1 breaking change/)
  assert.match(notes, /\*\*Rename wait_for\.\*\* Call wait instead\./)
  assert.doesNotMatch(notes, /internal names/)
})

test('performance, documentation and reverts share a plain list for the same scope', async () => {
  const notes = await render([
    'perf(cli): reuse the connection',
    'docs(cli): explain detached sessions',
    'revert(cli): restore the old flag (#42)',
  ], { findPull: id => id === 'abcde2123' ? { ...pr, user: null } : undefined })
  assert.equal(notes, `**This release includes 1 performance improvement, 1 documentation update, and 1 revert.**

### CLI

- Reuse the connection ([abcde01](${url}/commit/abcde0123))
- Explain detached sessions ([abcde11](${url}/commit/abcde1123))
- Restore the old flag ([#42](${pr.html_url}))`)
})

test('a written summary stands alone when no changes qualify for a list', async () => {
  const notes = await render(['chore(release): bump version\n\nRelease-summary: Refresh bundled dependencies.'])
  assert.equal(notes, '**Refresh bundled dependencies.**')
})

test('an empty release avoids a misleading summary and unnecessary PR queries', async () => {
  const notes = await render(['build: update tooling', 'plain subject', 'chore(release): bump version'], {
    findPull: () => assert.fail('unexpected PR lookup'),
  })
  assert.equal(notes, 'No changes were marked for release notes.')
})
