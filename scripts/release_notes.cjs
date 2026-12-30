const header = /^(feat|fix|perf|docs|revert|refactor)(?:\(([^()\s][^()\r\n]*)\))?(!)?: +(\S.*)$/
const titles = new Map([['', 'Breaking changes'], ['cli', 'CLI'], ['debug', 'Debugging'], ['vscode', 'VS Code']])
const capitalize = text => text.replace(/^[a-z]/, letter => letter.toUpperCase())

function overview(counts) {
  const labels = {
    feat: 'new feature', fix: 'bug fix', perf: 'performance improvement',
    docs: 'documentation update', revert: 'revert', breaking: 'breaking change',
  }
  const parts = []
  for (const [type, label] of Object.entries(labels)) {
    const count = counts.get(type)
    if (!count) continue
    const plural = type === 'fix' ? 'bug fixes' : label + 's'
    parts.push(`${count} ${count === 1 ? label : plural}`)
  }
  return `This release includes ${new Intl.ListFormat('en').format(parts)}.`
}

function reference(url, id, pr) {
  if (!pr) return `[${id.slice(0, 7)}](${url}/commit/${id})`
  const link = `[#${pr.number}](${pr.html_url})`
  return pr.user ? `${link}, [@${pr.user.login}](${pr.user.html_url})` : link
}

module.exports = async function releaseNotes({ log, url, previous, target, findPull }) {
  const fields = log.split('\0')
  const groups = new Map()
  let summary
  for (let i = 0; i + 1 < fields.length; i += 2) {
    // A regular GitHub merge puts the PR title after a blank line.
    const message = fields[i + 1].replace(/\r\n/g, '\n').replace(/^Merge pull request #\d+ from [^\n]+\n\n/, '')
    const subject = message.split('\n', 1)[0].replace(/ \(#\d+\)$/, '')
    if (subject.startsWith('chore(release):')) {
      summary = message.match(/^Release-summary: +(.+)$/m)?.[1].trim() || summary
    }
    const match = header.exec(subject)
    if (!match) continue
    const [, type, scope = 'general', bang, description] = match
    const upgrade = message.match(/^BREAKING[ -]CHANGE: +(\S.*(?:\n[ \t]+\S.*)*)/m)?.[1]
      .replace(/\n[ \t]+/g, ' ').trimEnd()
    const breaking = bang || upgrade
    if (type === 'refactor' && !breaking) continue

    const group = breaking ? '' : scope
    const title = capitalize(description.trimEnd())
    const end = /[.!?]$/.test(title) ? '' : '.'
    const text = upgrade ? `**${title}${end}** ${upgrade}` : title
    if (!groups.has(group)) groups.set(group, [])
    groups.get(group).push({ id: fields[i], type: breaking ? 'breaking' : type, text })
  }

  // Sort before deduplication so breaking changes win for multi-commit PRs.
  const seen = new Set()
  const counts = new Map()
  const sections = []
  for (const scope of [...groups.keys()].sort()) {
    const lines = []
    for (const { id, type, text } of groups.get(scope)) {
      const pr = await findPull(id)
      if (pr) {
        if (seen.has(pr.number)) continue
        seen.add(pr.number)
      }
      counts.set(type, (counts.get(type) || 0) + 1)
      lines.push(`- ${text} (${reference(url, id, pr)})`)
    }
    if (!lines.length) continue
    const title = titles.get(scope) || capitalize(scope)
    sections.push(`### ${title}\n\n${lines.join('\n')}`)
  }

  if (summary || sections.length) sections.unshift(`**${summary || overview(counts)}**`)
  else sections.push('No changes were marked for release notes.')
  if (previous) sections.push(`[Full changelog](${url}/compare/${previous}...${target})`)
  return sections.join('\n\n')
}
