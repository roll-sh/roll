/// <reference types="vite/client" />

/** The files each card's page is in, by its kind (card-code.ts). Empty but for the server's build. */
declare module "virtual:card-code" {
  const code: Partial<Record<string, string[]>>;
  export default code;
}

interface ImportMetaEnv {
  /** The rolld API as browsers reach it, built into the client (default `http://127.0.0.1:7070`). */
  readonly VITE_ROLL_API?: string;
}

interface ImportMeta {
  readonly env: ImportMetaEnv;
}
