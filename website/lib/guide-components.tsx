import { Accordion, Accordions } from 'fumadocs-ui/components/accordion';
import { Callout } from 'fumadocs-ui/components/callout';
import { Tab, Tabs } from 'fumadocs-ui/components/tabs';
import { TypeTable, type TypeNode } from 'fumadocs-ui/components/type-table';
import { Children, isValidElement, type ComponentProps, type ReactNode } from 'react';
import type { MDXComponents } from 'mdx/types';

function childrenOf(node: ReactNode): ReactNode {
  return isValidElement<{ children?: ReactNode }>(node) ? node.props.children : undefined;
}

function textOf(node: ReactNode): string {
  if (typeof node === 'string' || typeof node === 'number') return String(node);
  if (Array.isArray(node)) return node.map(textOf).join('');
  if (isValidElement(node)) return textOf(childrenOf(node));
  return '';
}

function marker(node: ReactNode): string | undefined {
  const match = textOf(node).match(/^\[!([^\]]+)\]$/);
  return match?.[1];
}

function tableRows(children: ReactNode): ReactNode[][] {
  const rows: ReactNode[][] = [];
  for (const node of Children.toArray(children)) {
    if (isValidElement(node) && node.type === 'tr') {
      rows.push(Children.toArray(childrenOf(node)).filter(isValidElement).map(childrenOf));
    } else if (isValidElement(node)) {
      rows.push(...tableRows(childrenOf(node)));
    }
  }
  return rows;
}

function ConfigurationTable({ slug, kind, children }: {
  slug: string;
  kind: string;
  children: ReactNode;
}) {
  const [headers, ...rows] = tableRows(children);
  if (!headers || !rows.length) return <>{children}</>;
  const entries: [string, TypeNode][] = rows.map((cells) => {
    const name = textOf(cells[0]);
    if (kind === 'retention') {
      return [name, { type: 'retention budget', default: cells[1] }];
    }
    if (kind === 'workflow') {
      return [name, {
        type: 'workflow bound',
        default: cells[1],
        description: <p><strong>{headers[2]}: </strong>{cells[2]}</p>,
      }];
    }
    return [name, {
      type: name.endsWith(' COUNT') ? 'count' : 'JSON policy',
      description: cells[1],
    }];
  });
  return <TypeTable id={`${slug}-${kind}-configuration`} type={Object.fromEntries(entries)} />;
}

function ExampleTabs({ slug, children }: { slug: string; children: ReactNode[] }) {
  const examples: { label: string; content: ReactNode[] }[] = [];
  for (const node of children) {
    const label = marker(node)?.match(/^GUIDE-TAB (.+)$/)?.[1];
    if (label) examples.push({ label, content: [] });
    else if (examples.length) examples[examples.length - 1].content.push(node);
    else return <>{children}</>;
  }
  if (examples.length < 2) return <>{children}</>;
  const labels = examples.map(({ label }) => label);
  return (
    <Tabs items={labels} groupId={`${slug}-${labels.join('-')}`}>
      {examples.map(({ label, content }) => <Tab key={label}>{content}</Tab>)}
    </Tabs>
  );
}

/** Render site-only Markdown markers without copying content from the source guides. */
export function guideComponents(slug: string) {
  return {
    blockquote({ children, ...props }: ComponentProps<'blockquote'>) {
      const [first, ...body] = Children.toArray(children).filter((node) => typeof node !== 'string' || node.trim() !== '');
      const kind = marker(first);
      if (kind === 'NOTE' || kind === 'TIP' || kind === 'WARNING' || kind === 'CAUTION' || kind === 'IMPORTANT') {
        const type = kind === 'NOTE' ? 'info' : kind === 'TIP' ? 'idea' : kind === 'CAUTION' ? 'error' : 'warn';
        return <Callout type={type}>{body}</Callout>;
      }
      if (kind === 'GUIDE-TABS') return <ExampleTabs slug={slug}>{body}</ExampleTabs>;
      if (kind?.startsWith('GUIDE-TYPES ')) {
        return <ConfigurationTable slug={slug} kind={kind.slice('GUIDE-TYPES '.length)}>{body}</ConfigurationTable>;
      }
      if (kind?.startsWith('GUIDE-DETAILS ')) {
        return (
          <Accordions type="single" collapsible>
            <Accordion title={kind.slice('GUIDE-DETAILS '.length)}>{body}</Accordion>
          </Accordions>
        );
      }
      return <blockquote {...props}>{children}</blockquote>;
    },
  } satisfies MDXComponents;
}
