import { DocsLayout } from 'fumadocs-ui/layouts/docs';
import { source } from '../../lib/source';

export default function Layout({ children }: { children: React.ReactNode }) {
  return (
    <DocsLayout
      tree={source.pageTree}
      nav={{ title: <><span className="font-mono font-bold text-fd-primary">&gt;_</span> Terminal Engine</>, url: '/docs' }}
      githubUrl="https://github.com/reyamira/terminal-engine"
    >
      {children}
    </DocsLayout>
  );
}
