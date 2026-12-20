// Site-only presentation markers. The Markdown guides remain the source of truth.
const callouts = {
  quickstart: [['Keep engine packages on the same version.', 'NOTE']],
  embedding: [['Treat a local PTY as code execution', 'WARNING']],
  automation: [['For owned PTYs, inspect input receipts', 'WARNING']],
  operations: [
    ['Use the actual absolute path to your trusted build.', 'WARNING'],
    ['Hosts start read-only.', 'WARNING'],
  ],
  remote: [
    ['The engine does not connect to external peers', 'WARNING'],
    ['**Pair only trusted machines.**', 'WARNING'],
    ['Queue admission is not delivery.', 'WARNING'],
  ],
  rendering: [['Review the [rendering parity audit]', 'WARNING']],
  python: [['Agent status, execution contexts, and terminal modes', 'WARNING']],
  node: [['`send` returns admission evidence', 'WARNING']],
  'recording-recovery': [
    ['Queue admission never proves durability.', 'WARNING'],
    ['Restore only trusted snapshots.', 'WARNING'],
  ],
  reproduction: [
    ['The command is not sandboxed.', 'WARNING'],
    ['Public values, paths, artifact labels, and explicitly retained output', 'WARNING'],
  ],
  distribution: [['Use a fresh output directory for each build.', 'NOTE']],
  performance: [['Use these as local investigation thresholds', 'NOTE']],
};

const configurationTables = {
  embedding: ['| Resource | Limit |', 'retention'],
  operations: ['| Host flag | Policy |', 'host-policy'],
  workflows: ['| Bound | Request default | Default host ceiling |', 'workflow'],
};

const optionalSections = {
  python: { 'Verify optional native clients': 'Optional native client verification' },
  development: { 'Private Iroh experiments': 'Optional Iroh experiments' },
  rendering: { 'Opt-in WGPU pipeline measurements': 'Measurement fields and limits' },
  performance: { 'Matched evidence and admission limits': 'Reference evidence and admission limits' },
};

function quote(marker, markdown) {
  return `> ${marker}\n>\n${markdown.trim().split('\n').map((line) => line ? `> ${line}` : '>').join('\n')}`;
}

function tabs(examples) {
  const body = examples.map(({ label, command }) =>
    `[!GUIDE-TAB ${label}]\n\n\`\`\`sh\n${command}\n\`\`\``).join('\n\n');
  return quote('[!GUIDE-TABS]', body);
}

// Group only adjacent alternatives. Setup commands and sequential steps stay visible.
function commandTabs(slug, block) {
  if (!['operations', 'distribution', 'development'].includes(slug)) return block;
  const match = block.match(/^```sh\n([\s\S]*?)\n```$/);
  if (!match) return block;
  const lines = match[1].split('\n');
  const parts = [];
  let pending = [];
  const flush = () => {
    if (pending.length) parts.push(`\`\`\`sh\n${pending.join('\n')}\n\`\`\``);
    pending = [];
  };
  for (let i = 0; i < lines.length; i++) {
    const first = lines[i];
    const second = lines[i + 1];
    const surfacePair = second !== undefined &&
      first.endsWith(' --surface cli') &&
      second === first.replace(/ --surface cli$/, ' --surface mcp');
    const transportPair = slug === 'development' && second !== undefined &&
      first.includes('--example pty_scale -- dedicated ') &&
      second === first.replace('-- dedicated ', '-- sharded ');
    if (!surfacePair && !transportPair) {
      pending.push(first);
      continue;
    }
    flush();
    const labels = surfacePair ? ['CLI', 'MCP'] : ['Dedicated PTY workers', 'Shared PTY workers'];
    parts.push(tabs([
      { label: labels[0], command: first },
      { label: labels[1], command: second },
    ]));
    i++;
  }
  if (!parts.length) return block;
  flush();
  return parts.join('\n\n');
}

function proseMarkup(slug, markdown) {
  return markdown.split(/(\n[ \t]*\n)/).map((block) => {
    const trimmed = block.trim();
    const table = configurationTables[slug];
    if (table && trimmed.split('\n')[0] === table[0]) {
      return block.replace(trimmed, quote(`[!GUIDE-TYPES ${table[1]}]`, trimmed));
    }
    for (const [prefix, kind] of callouts[slug] ?? []) {
      if (trimmed.startsWith(prefix)) {
        return block.replace(trimmed, quote(`[!${kind}]`, trimmed));
      }
    }
    if (slug === 'remote' && trimmed.startsWith('The sender compares transmission savings')) {
      return block.replace(trimmed, quote('[!GUIDE-DETAILS Image compression policy]', trimmed));
    }
    return block;
  }).join('');
}

function sectionAccordions(slug, markdown) {
  const sections = optionalSections[slug];
  if (!sections) return markdown;
  const lines = markdown.split('\n');
  const headings = [];
  let fence;
  for (let i = 0; i < lines.length; i++) {
    const code = lines[i].match(/^(`{3,}|~{3,})/);
    if (code) {
      if (!fence) fence = code[1];
      else if (code[1][0] === fence[0] && code[1].length >= fence.length) fence = undefined;
      continue;
    }
    if (fence) continue;
    const heading = lines[i].match(/^(#{1,6}) (.+)$/);
    if (heading) headings.push({ line: i, level: heading[1].length, title: heading[2] });
  }
  // Work backwards so the original line positions remain valid.
  for (let i = headings.length - 1; i >= 0; i--) {
    const heading = headings[i];
    const title = sections[heading.title];
    if (!title) continue;
    const next = headings.slice(i + 1).find((candidate) => candidate.level <= heading.level);
    const end = next?.line ?? lines.length;
    // Leave the canonical heading outside the accordion so existing anchors stay visible.
    const body = lines.slice(heading.line + 1, end).join('\n').trim();
    if (!body || body.startsWith('> [!GUIDE-DETAILS ')) continue;
    lines.splice(heading.line + 1, end - heading.line - 1,
      '', quote(`[!GUIDE-DETAILS ${title}]`, body), '');
  }
  return lines.join('\n');
}

/** Add plain Markdown markers after the site's existing link and code transforms. */
export function guideMarkup(slug, markdown) {
  if (!callouts[slug] && !configurationTables[slug] && !optionalSections[slug] && slug !== 'development') {
    return markdown;
  }
  const fencePattern = /^(`{3,}|~{3,})[^\n]*\n[\s\S]*?^\1[ \t]*(?=\n|$)/gm;
  let cursor = 0;
  let result = '';
  for (const match of markdown.matchAll(fencePattern)) {
    result += proseMarkup(slug, markdown.slice(cursor, match.index));
    result += commandTabs(slug, match[0]);
    cursor = match.index + match[0].length;
  }
  result += proseMarkup(slug, markdown.slice(cursor));
  return sectionAccordions(slug, result);
}
