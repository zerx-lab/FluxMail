// The Rust root tested from TypeScript: `nsh test` runs this file in a
// headless runner it builds with the crate, and `open(".")` starts the root
// (`nsh.json` "root").
//
// A smoke test: it holds whatever the machine's disk contains. The runner's
// engine may keep no data directory, in which case the page reports that its
// storage cannot open; with one, it shows the add-account form. The flows
// that need a database are in `tests/accounts.rs`.
import { expect, open, test } from "nsh/test";

test("the root opens the accounts page and leaves loading", async () => {
  const app = await open(".");
  expect(app.texts()).toContain("Accounts");
  await app.waitUntil(
    () => app.shows("Add account") || app.shows("Couldn’t open your accounts"),
  );
  expect(app.shows("Opening your accounts…")).toBe(false);
});
