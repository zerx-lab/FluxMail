// The Rust root tested from TypeScript: `nsh test` runs this file in a
// headless runner it builds with the crate, and `open(".")` starts the root
// (`nsh.json` "root").
//
// A smoke test: it holds whatever the machine's disk contains. The runner's
// engine may keep no data directory, in which case the window reports that
// its storage cannot open; with one, it shows the welcome (no account yet)
// or the mailboxes. The flows that need a database are in `tests/*.rs`.
import { expect, open, test } from "nsh/test";

test("the root leaves loading for the welcome, the mail or the failure", async () => {
  const app = await open(".");
  await app.waitUntil(
    () =>
      app.shows("Welcome to FluxMail") ||
      app.shows("Inbox") ||
      app.shows("Couldn’t open your accounts"),
  );
  expect(app.shows("Opening your accounts…")).toBe(false);
});
