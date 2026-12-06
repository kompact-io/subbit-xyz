// Whether the app looks for a dev-store.json (see dev-store.sh): the dev server, and the
// e2e build (`npm run build:e2e`). Vite replaces both statically, so a production build
// carries no trace of it.
export const devStore = import.meta.env.DEV || import.meta.env.MODE === "e2e";
