import type { Folder, Root } from 'fumadocs-core/page-tree';
import { DocsLayout } from 'fumadocs-ui/layouts/docs';
import { source } from '../../lib/source';

const sectionIcons: Record<string, string> = {
  'Getting started': 'm12 3 3 6 6 3-6 3-3 6-3-6-6-3 6-3Z',
  Embedding: 'M4 4h16v16H4ZM9 9l-3 3 3 3m6-6 3 3-3 3',
  Automation: 'm13 2-9 12h7l-1 8 10-13h-7Z',
  Clients: 'M3 4h13v10H3Zm4 10v4m-3 0h9m5-10h3v13h-8v-5',
  'Remote sessions': 'M12 8V4m-7 12v-4h14v4M9 2h6v6H9ZM2 16h6v6H2Zm14 0h6v6h-6Z',
  Reference: 'M12 5C9 3 5 3 2 4v15c3-1 7-1 10 1m0-15c3-2 7-2 10-1v15c-3-1-7-1-10 1Z',
};

function groupSidebar(tree: Root): Root {
  const children: Root['children'] = [];
  let group: Folder | undefined;

  for (const node of tree.children) {
    if (node.type === 'separator') {
      const iconPath = sectionIcons[String(node.name)];
      group = {
        type: 'folder',
        $id: node.$id,
        name: node.name,
        icon: node.icon ?? (iconPath ? (
          <svg
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.5"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
            focusable="false"
          >
            <path d={iconPath} />
          </svg>
        ) : undefined),
        collapsible: true,
        defaultOpen: false,
        children: [],
      };
      children.push(group);
    } else {
      (group ? group.children : children).push(node);
    }
  }

  return { ...tree, children };
}

const docsTree = groupSidebar(source.pageTree);

export default function Layout({ children }: { children: React.ReactNode }) {
  return (
    <DocsLayout
      tree={docsTree}
      nav={{ title: <><span className="font-mono font-bold text-fd-primary">&gt;_</span> Terminal Engine</>, url: '/docs' }}
      githubUrl="https://github.com/reyamira/terminal-engine"
    >
      {children}
    </DocsLayout>
  );
}
