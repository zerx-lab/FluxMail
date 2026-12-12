import { mount } from "nsh";
import { App } from "fluxmail/native";
import { shellInfo, checkForPackage, downloadPackage } from "nsh/updater";
import { ModuleHost } from "./modules/host";
import { readerControls } from "./modules/reader";

// The native App owns the engine, windows and navigation for the lifetime of
// this session. Only contributions below it are mounted and removed.
const modules = [readerControls];
mount(() => (
  <App>
    <ModuleHost modules={modules} />
  </App>
));

// Never interrupt a draft or block opening the local mailbox. The installed
// launcher owns trust, trial and rollback; a download is for the next launch.
async function stageUiUpdate() {
  if (!shellInfo().packages) return;
  const update = await checkForPackage();
  if (update) await downloadPackage();
}

void stageUiUpdate().catch((error) => console.warn("FluxMail UI update not staged", error));
