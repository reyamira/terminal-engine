import type { Metadata } from 'next';
import {
  DocsBody, DocsDescription, DocsPage, DocsTitle, EditOnGitHub,
  MarkdownCopyButton, PageLastUpdate,
} from 'fumadocs-ui/layouts/docs/page';
import components from 'fumadocs-ui/mdx';
import { notFound } from 'next/navigation';
import sources from '../../../.generated/sources.json';
import { guideComponents } from '../../../lib/guide-components';
import { introComponents } from '../../../lib/intro-components';
import { source } from '../../../lib/source';

type Props = { params: Promise<{ slug?: string[] }> };

export function generateStaticParams() {
  return source.generateParams();
}

async function getPage({ params }: Props) {
  return source.getPage((await params).slug) ?? notFound();
}

export async function generateMetadata(props: Props): Promise<Metadata> {
  const { title, description } = (await getPage(props)).data;
  return { title, description };
}

export default async function Page(props: Props) {
  const { data, slugs } = await getPage(props);
  const slug = slugs[0] ?? 'index';
  const { path, updated } = sources[slug as keyof typeof sources];
  const overrides = path.startsWith('website/') ? introComponents : guideComponents(slug);
  const Content = data.body;
  return (
    <DocsPage toc={data.toc} tableOfContent={{ style: 'clerk' }}>
      <DocsTitle>{data.title}</DocsTitle>
      <DocsDescription>{data.description}</DocsDescription>
      <div className="flex flex-wrap gap-2">
        <MarkdownCopyButton markdownUrl={`/markdown/${slug}.md`} />
        <EditOnGitHub href={`https://github.com/reyamira/terminal-engine/edit/main/${path}`} />
      </div>
      <DocsBody><Content components={{ ...components, ...overrides }} /></DocsBody>
      {updated && <PageLastUpdate date={new Date(updated)} />}
    </DocsPage>
  );
}
