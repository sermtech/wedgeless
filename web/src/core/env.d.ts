// Vite: the bundled URL of a worker script (used for the AudioWorklet module).
declare module "*?worker&url" {
  const url: string;
  export default url;
}
