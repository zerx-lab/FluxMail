// TSX host fixture exercising FluxMail's modular UI, declarative hot-swap
// components, and protocol/navigation host bridge (`fluxmail/native`).
import { mount, signal, Text, View } from "nsh";
import { Button } from "nsh/base";
import { ModuleHost, type UiModule } from "../../modules/host";
import { readerControls } from "../../modules/reader";
import {
  App,
  CommandExt,
  ExtensionHost,
  ExtensionSlot,
  FluxMailNav,
  SettingsSectionExt,
  SurfaceOverride,
  WorkspacePlace,
} from "fluxmail/native";

function ExtensionHarness() {
  const slotVersion = signal(1);
  const triageCount = signal(0);
  const overrideWelcome = signal(false);
  const apiVer = ExtensionHost.apiVersion();
  const feature: UiModule = {
    id: "fixture.feature",
    minApi: 1,
    version: 1,
    enabled: overrideWelcome,
    component: () => (
      <SurfaceOverride
        surface="welcome"
        id="fixture.welcome.override"
        priority={10}
        render={() => (
          <View class="flex-1 items-center justify-center bg-background p-8">
            <Text class="text-lg text-foreground">Hot-Swapped Custom Welcome Surface</Text>
          </View>
        )}
      />
    ),
  };
  const dependent: UiModule = {
    id: "fixture.dependent",
    minApi: 1,
    version: 1,
    requires: { "fixture.feature": 1 },
    component: () => (
      <ExtensionSlot slot="titlebarStart" id="fixture.status" render={() => <Text>Active</Text>} />
    ),
  };
  const rejected: UiModule = {
    id: "fixture.unsupported",
    version: 1,
    minApi: apiVer + 1,
    component: () => (
      <ExtensionSlot slot="titlebarStart" id="fixture.error" render={() => <Text>Unsupported</Text>} />
    ),
  };
  const modules = [
    readerControls,
    dependent,
    feature,
    rejected,
    { ...rejected, id: "fixture.future", minApi: 1, requires: { "fixture.feature": 2 } },
    { ...rejected, id: "fixture.cycle", minApi: 1, requires: { "fixture.cycle": 1 } },
  ];

  return (
    <App ephemeral>
      <ExtensionSlot
        slot="titlebarEnd"
        id="fixture.titlebar"
        render={() => (
          <View class="flex-row items-center gap-2">
            <Text class="text-xs text-muted-foreground">{`API v${apiVer}`}</Text>
            <Text class="text-xs text-foreground">{`TSX Slot v${slotVersion()}`}</Text>
            <Text class="text-xs text-foreground">{`Triage Count: ${triageCount()}`}</Text>
            <Button
              class="rounded-(--radius) bg-muted px-2 py-1"
              onPress={() => slotVersion.update((v) => v + 1)}
            >
              <Text class="text-xs text-foreground">Upgrade Slot</Text>
            </Button>
            <Button
              class="rounded-(--radius) bg-muted px-2 py-1"
              onPress={() => overrideWelcome.update((on) => !on)}
            >
              <Text class="text-xs text-foreground">Toggle Welcome Override</Text>
            </Button>
          </View>
        )}
      />

      <ExtensionSlot
        slot="welcomeActions"
        id="fixture.welcome.card"
        render={() => (
          <View class="rounded-(--radius) border border-border bg-card px-3 py-2">
            <Text class="text-sm text-foreground">Welcome Plugin Card</Text>
          </View>
        )}
      />

      <WorkspacePlace
        id="fixture.automations"
        label="Automations"
        icon="star"
        render={() => (
          <View class="flex-1 items-center justify-center gap-4 bg-card p-6">
            <Text class="text-base text-foreground">Automations Workspace Active</Text>
            <Button
              class="rounded-(--radius) bg-primary px-3 py-1.5"
              onPress={() => {
                void FluxMailNav.openSettings("fixture.rules");
              }}
            >
              <Text class="text-sm text-primary-foreground">Open Plugin Settings</Text>
            </Button>
          </View>
        )}
      />

      <SettingsSectionExt
        id="fixture.rules"
        label="Rules Engine"
        icon="settings"
        render={() => (
          <View class="rounded-(--radius) border border-border bg-card p-4">
            <Text class="text-sm text-foreground">Rules Engine Settings Body</Text>
          </View>
        )}
      />

      <CommandExt
        id="fixture.triage"
        title="Run Triage Bot"
        onRun={() => triageCount.update((c) => c + 1)}
      />

      <ModuleHost modules={modules} />
    </App>
  );
}

mount(ExtensionHarness);
