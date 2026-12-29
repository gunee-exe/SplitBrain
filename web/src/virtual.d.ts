declare module 'virtual:wasm' {
  /** Base64 of the engine in the single-file build, null in the hosted one. */
  const wasm: string | null;
  export default wasm;
}
