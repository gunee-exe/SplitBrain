/// <reference types="vitest/config" />
import { existsSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { defineConfig, type Plugin } from 'vite';

const wasmPath = fileURLToPath(new URL('./public/splitbrain.wasm', import.meta.url));

/** `virtual:wasm` is null in the hosted build (the engine is fetched) and base64 in the single-file one. */
function inlineWasm(single: boolean): Plugin {
  return {
    name: 'sb-inline-wasm',
    resolveId: (id) => (id === 'virtual:wasm' ? '\0sb-wasm' : null),
    load(id) {
      if (id !== '\0sb-wasm') return null;
      if (!single) return 'export default null';
      if (!existsSync(wasmPath)) {
        // A single file without an engine is only useful with ?mock, so it must be asked for.
        if (process.env.SB_NO_WASM !== '1') this.error('public/splitbrain.wasm is missing: build it first, or set SB_NO_WASM=1 for a ?mock-only file');
        return 'export default null';
      }
      return `export default ${JSON.stringify(readFileSync(wasmPath).toString('base64'))}`;
    },
  };
}

/** Folds the one JS and one CSS file into index.html. */
function singleFile(): Plugin {
  return {
    name: 'sb-single-file',
    enforce: 'post',
    generateBundle(_o, bundle) {
      const html = bundle['index.html'];
      if (html?.type !== 'asset') return;
      let src = String(html.source);
      for (const [name, f] of Object.entries(bundle)) {
        const file = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
        if (f.type === 'chunk') {
          const code = f.code.replace(/<\/(script)/gi, '<\\/$1').replace(/<!--/g, '<\\!--');
          src = src.replace(new RegExp(`<script[^>]*${file}"[^>]*></script>`), '').replace('</body>', () => `<script type="module">${code}</script>\n</body>`);
        } else if (name.endsWith('.css')) {
          src = src.replace(new RegExp(`<link[^>]*${file}"[^>]*>`), () => `<style>${String(f.source)}</style>`);
        } else continue;
        delete bundle[name];
      }
      html.source = src;
    },
  };
}

export default defineConfig(({ mode }) => {
  const single = mode === 'single';
  return {
    base: './',
    plugins: [inlineWasm(single), ...(single ? [singleFile()] : [])],
    publicDir: single ? false : 'public',
    build: {
      outDir: single ? 'dist-single' : 'dist',
      target: 'es2022',
      modulePreload: false,
      ...(single ? { assetsInlineLimit: 100_000_000, cssCodeSplit: false } : {}),
    },
    worker: { format: 'es' as const, plugins: () => [] },
    test: { include: ['test/**/*.test.ts'] },
  };
});
