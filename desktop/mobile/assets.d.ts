// Metro resolves bundled assets to a module id, but TypeScript does not know the
// extension. Declared once here so font and image imports are static and the
// `require()` style import rule stays satisfied.
declare module '*.woff2' {
  const asset: number;
  export default asset;
}
