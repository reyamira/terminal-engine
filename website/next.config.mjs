import { createMDX } from 'fumadocs-mdx/next';
import './prepare-docs.mjs';

export default createMDX()({
  async redirects() {
    return [{ source: '/', destination: '/docs', permanent: false }];
  },
});
