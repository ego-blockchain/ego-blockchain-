import { fileURLToPath } from 'node:url';
import path from 'node:path';

const here = path.dirname(fileURLToPath(import.meta.url));

export default {
  input: path.join(here, 'entry.ts'),
  platform: 'node',
  output: { file: path.join(here, '../sale-signer.cjs'), format: 'cjs', minify: true },
};
