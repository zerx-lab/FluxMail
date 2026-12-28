import "./process.js";
import server from "../.output/server/index.mjs";

export default {
  fetch(request, env) {
    // ESA passes its function variables here, not through `process.env`.
    process.env.FLUXMAIL_RELEASE_MANIFEST = env?.FLUXMAIL_RELEASE_MANIFEST ?? "";
    return server.fetch(request);
  },
};
