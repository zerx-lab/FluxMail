import "./process.js";
import server from "../.output/server/index.mjs";

export default {
  fetch(request) {
    return server.fetch(request);
  },
};
