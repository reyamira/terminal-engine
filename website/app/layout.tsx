import { RootProvider } from 'fumadocs-ui/provider/next';
import './global.css';

export const metadata = {
  title: { default: 'Terminal Engine', template: '%s | Terminal Engine' },
};

export default function Layout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en" suppressHydrationWarning>
      <body className="flex min-h-screen flex-col">
        <RootProvider>{children}</RootProvider>
      </body>
    </html>
  );
}
