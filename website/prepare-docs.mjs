import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { descriptions } from './descriptions.mjs';
import { guideMarkup } from './guide-markup.mjs';

const sections = {
  'Getting started': ['index', 'quickstart', 'examples'],
  'Embedding': ['embedding', 'rendering', 'intelligence', 'documents', 'recording-recovery', 'interchange'],
  'Automation': ['automation', 'operations', 'workflows', 'reproduction'],
  'Clients': ['client-interfaces', 'python', 'node'],
  'Remote sessions': ['remote', 'supervisor', 'device', 'relay', 'execution', 'collaboration', 'session-mobility', 'workspaces'],
  'Reference': ['diagnostics', 'observability', 'compatibility', 'development', 'distribution', 'performance', 'rendering-parity'],
};

// Preserve links and labels when copying the site-only MDX tutorials.
function tutorialMarkdown(content) {
  return content
    .replace(/^ *<Card title="([^"]+)" href="([^"]+)"(?: description="([^"]+)" \/)?>/gm,
      (_, title, href, description) => `- [${title}](${href}) ${description ?? ''}`)
    .replace(/^<Callout .*title="([^"]+)">/gm, '**$1**')
    .replace(/^  ( *)<File name="([^"]+)".*$/gm, '$1- `$2`')
    .replace(/^  ( *)<Folder name="([^"]+)".*$/gm, '$1- `$2/`')
    .replace(/^ *<\/?(?:Cards?|Steps?|Callout|Files|Folder)>\n/gm, '');
}

// Keep the Cargo and GitHub guides canonical. Only transform the site copies.
mkdirSync('.generated/docs', { recursive: true });
mkdirSync('public/markdown', { recursive: true });

// Walk history once. Source archives have no Git metadata.
const history = spawnSync('git', [
  'log', '--format=@%cI', '--name-only', '--', 'content', '../docs',
], { encoding: 'utf8' });
const dates = new Map();
let date;
for (const line of history.stdout?.split('\n') ?? []) {
  if (line.startsWith('@')) date = line.slice(1);
  else if (line && !dates.has(line)) dates.set(line, date);
}

const sources = {};
const pages = [];
for (const [section, slugs] of Object.entries(sections)) {
  pages.push(`---${section}---`, ...slugs);
  for (const slug of slugs) {
    const intro = slug === 'index' || slug === 'quickstart';
    const path = `${intro ? 'website/content' : 'docs'}/${slug}.md`;
    sources[slug] = { path, updated: dates.get(path) ?? null };
    const markdown = readFileSync(`../${path}`, 'utf8');
    const [, title, body] = markdown.match(/^# (.+)\n([\s\S]*)$/);
    const content = body
      .replace(/\]\(\.\.\//g, '](https://github.com/reyamira/terminal-engine/blob/main/')
      .replace(/\]\(([\w-]+)\.md(?=[#)])/g, '](/docs/$1')
      .replace(/^```rust(?:,\w+)?\n([\s\S]*?)^```/gm, (_, code) =>
        '```rust\n' + code.replace(/^# .*\n/gm, '') + '```');
    const header = `---\ntitle: ${JSON.stringify(title)}\ndescription: ${JSON.stringify(descriptions[slug])}\n---\n`;
    const extension = intro ? 'mdx' : 'md';
    const article = intro ? content : guideMarkup(slug, content);
    writeFileSync(`.generated/docs/${slug}.${extension}`, header + article);
    const copy = intro ? tutorialMarkdown(content) : content;
    writeFileSync(`public/markdown/${slug}.md`, `# ${title}\n${copy}`);
  }
}
writeFileSync('.generated/docs/meta.json', JSON.stringify({ pages }));
writeFileSync('.generated/sources.json', JSON.stringify(sources));
