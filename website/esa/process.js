// ESA has no global `process`, and the server reads `process.env` while it loads.
// `entry.js` imports this file first for that reason.
globalThis.process ??= { env: {} };
