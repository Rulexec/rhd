import { mount } from 'svelte';
import App from './App.svelte';
import { ensureParserLoaded } from './lib/commands/token.js';

// vite's default build target has no top-level await, so boot in an async
// IIFE: load the wasm commands parser before mounting the app.
async function main() {
  await ensureParserLoaded();
  return mount(App, {
    target: document.getElementById('app')!
  });
}

export default main();
