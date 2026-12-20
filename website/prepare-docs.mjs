import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';

const sections = {
  'Getting started': ['index', 'quickstart', 'examples'],
  'Embedding': ['embedding', 'rendering', 'intelligence', 'documents', 'recording-recovery', 'interchange'],
  'Automation': ['automation', 'operations', 'workflows', 'reproduction'],
  'Clients': ['client-interfaces', 'python', 'node'],
  'Remote sessions': ['remote', 'supervisor', 'device', 'relay', 'execution', 'collaboration', 'session-mobility', 'workspaces'],
  'Reference': ['diagnostics', 'observability', 'compatibility', 'development', 'distribution', 'performance', 'rendering-parity'],
};

// Keep the Cargo and GitHub guides canonical. Only transform the site copies.
mkdirSync('.generated', { recursive: true });
const pages = [];
for (const [section, slugs] of Object.entries(sections)) {
  pages.push(`---${section}---`, ...slugs);
  for (const slug of slugs) {
    const dir = ['index', 'quickstart'].includes(slug) ? 'content' : '../docs';
    const markdown = readFileSync(`${dir}/${slug}.md`, 'utf8');
    const [, title, body] = markdown.match(/^# (.+)\n([\s\S]*)$/);
    const content = body
      .replace(/\]\(\.\.\//g, '](https://github.com/reyamira/terminal-engine/blob/main/')
      .replace(/\]\(([\w-]+)\.md(?=[#)])/g, '](/docs/$1')
      .replace(/^```rust(?:,\w+)?\n([\s\S]*?)^```/gm, (_, code) =>
        '```rust\n' + code.replace(/^# .*\n/gm, '') + '```');
    writeFileSync(`.generated/${slug}.md`, `---\ntitle: ${JSON.stringify(title)}\n---\n${content}`);
  }
}
writeFileSync('.generated/meta.json', JSON.stringify({ pages }));
