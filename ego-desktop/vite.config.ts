import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { resolve } from 'path';

const noInlineStyle = {
  name: 'no-inline-style',
  transformIndexHtml(html: string, ctx: { bundle?: unknown }) {
    if (ctx.bundle && /<style[\s>]/i.test(html)) {
      throw new Error('A <style> block in an HTML page makes the installed app drop every style the pages add, such as the games. Put it in public/*.css.');
    }
  },
};

export default defineConfig({
  plugins: [react(), noInlineStyle],
  optimizeDeps: {
    include: ['monaco-editor/esm/vs/editor/editor.worker'],
  },
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
  },
  envPrefix: ['VITE_', 'TAURI_'],
  build: {
    target: ['chrome105', 'edge105'],
    minify: !process.env.TAURI_DEBUG ? 'esbuild' : false,
    sourcemap: !!process.env.TAURI_DEBUG,
    rollupOptions: {
      input: {
        main: resolve(__dirname, 'index.html'),
        approve: resolve(__dirname, 'approve.html'),
      },
    },
  },
});
