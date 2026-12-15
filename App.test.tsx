// Headless integration tests covering both the pure Rust root (`open(".")`) and
// the dynamic TSX / `.nshpkg` extension & hot-swap bridge (`fluxmail/native`).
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

test("the dynamic shell can restore quick reply without reopening the app", async () => {
  // The headless runner has no persistent data directory. Exercise the same
  // modules with the ephemeral native store, not the user's real accounts.
  const app = await open("./tests/tsx/extension_host_fixture.tsx", {
    platform: "macos",
    width: 1120,
    height: 760,
  });
  await app.waitFor("Welcome to FluxMail");
  // Extension commands can be outside the palette's virtualized window.
  const findQuickReply = async () => {
    await app.keyboard.press("mod+k");
    await app.type("text:Type a command", "quick reply");
  };
  await findQuickReply();
  await app.press("Hide quick reply");
  await findQuickReply();
  await app.press("Show quick reply");
  await findQuickReply();
  await app.waitFor("Hide quick reply");
});

test("TSX extensions inject slots, workspaces, commands and hot-swap surfaces", async () => {
  const app = await open("./tests/tsx/extension_host_fixture.tsx", {
    platform: "macos",
    width: 1120,
    height: 760,
  });

  // Slot injection into TitlebarEnd and WelcomeActions renders immediately.
  await app.waitFor("TSX Slot v1");
  await app.waitFor("Welcome Plugin Card");
  await app.waitFor("API v2");

  // Live signal update hot-swaps slot contribution in place without reload.
  await app.press("Upgrade Slot");
  await app.waitFor("TSX Slot v2");
  expect(app.shows("TSX Slot v1")).toBe(false);

  // Dynamic WorkspacePlace appears in activity rail and opens as a workbench tab.
  await app.press("role:tab[Automations]");
  await app.waitFor("Automations Workspace Active");

  // Dynamic SettingsSectionExt appears inside Settings.
  await app.press("Open Plugin Settings");
  await app.waitFor("Rules Engine Settings Body");

  // Dynamic CommandExt appears in Cmd+K palette and executes its TSX handler.
  await app.keyboard.press("mod+k");
  await app.type("text:Type a command", "Triage");
  await app.waitFor("Run Triage Bot");
  await app.press("Run Triage Bot");
  await app.waitFor("Triage Count: 1");

  // Return to Mail tab and dynamically hot-swap the Welcome surface, then unmount
  // the override to verify clean fallback to the built-in surface.
  await app.press("role:tab[Mail] >> nth=0");
  await app.waitFor("Welcome to FluxMail");
  await app.press("Toggle Welcome Override");
  await app.waitFor("Hot-Swapped Custom Welcome Surface");
  await app.waitFor("Active");
  expect(app.shows("Unsupported")).toBe(false);
  expect(app.shows("Welcome to FluxMail")).toBe(false);

  await app.press("Toggle Welcome Override");
  await app.waitFor("Welcome to FluxMail");
  expect(app.shows("Hot-Swapped Custom Welcome Surface")).toBe(false);
  await app.waitUntil(() => !app.shows("Active"));
  expect(app.shows("Triage Count: 1")).toBe(true);
});
