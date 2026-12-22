// Ambient `console` declaration for the Aegis-MT QuickJS sandbox when type-checking
// with `"lib": ["ES2022"]` and `"types": []` (where DOM/Node globals are excluded).
// Kept separate from `aegis.d.ts` so copying `aegis.d.ts` into a project that
// already includes DOM or Node types does not cause a TS2403 conflict on `console`.

export {};

declare global {
  interface AegisConsole {
    log(message: string): void;
    info(message: string): void;
    warn(message: string): void;
    error(message: string): void;
    debug(message: string): void;
  }

  const console: AegisConsole;
}
