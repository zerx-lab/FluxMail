import { platform, signal, View } from "nsh";
import { t } from "nsh/i18n";
import { CommandExt, SurfaceOverride } from "fluxmail/native";
import type { UiModule } from "./host";

function ReaderControls() {
  const hidden = signal(false);
  return (
    <>
      <CommandExt
        id="fluxmail.reader.toggleQuickReply"
        title={hidden() ? t("mail.reader.show_quick_reply") : t("mail.reader.hide_quick_reply")}
        onRun={() => hidden.update((value) => !value)}
      />
      <If when={hidden()}>
        <SurfaceOverride
          id="fluxmail.reader.hideQuickReply"
          surface="readerQuickReply"
          render={() => <View />}
        />
      </If>
    </>
  );
}

export const readerControls: UiModule = {
  id: "fluxmail.reader.controls",
  version: 1,
  minApi: 2,
  enabled: () => platform.desktop,
  component: ReaderControls,
};
