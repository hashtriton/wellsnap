import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createT } from "../shared/i18n";
import type { AppInfo, Lang, Platform } from "../shared/ipc";
import { App } from "./App";

const state = vi.hoisted(() => ({ info: null as AppInfo | null, done: true as boolean | null }));
vi.mock("../shared/ui/hooks", () => ({
  useAppInfo: () => ({ info: state.info, refresh: vi.fn(), recheckScreen: vi.fn() }),
  useSettings: () => ({
    settings: state.done === null ? null : { onboardingDone: state.done, crashReports: "never", usageStats: false, autostart: false },
    update: vi.fn(),
    retry: vi.fn(),
  }),
}));

function render(lang: Lang, allowed: boolean | null, hash = "#screen", platform: Platform = "macos", done: boolean | null = true) {
  vi.stubGlobal("navigator", { language: lang, userAgent: platform === "macos" ? "Macintosh" : "Windows" });
  vi.stubGlobal("window", { location: { hash } });
  state.done = done;
  state.info = allowed === null ? null : ({ platform, screenPermission: allowed, inputPermission: false, telemetry: true } as AppInfo);
  return renderToStaticMarkup(createElement(App));
}

afterEach(() => vi.unstubAllGlobals());

describe("first capture after a macOS permission denial", () => {
  for (const lang of ["en", "ru"] as const) {
    const t = createT(lang);

    it(`opens screen settings help instead of repeating a blocked capture (${lang})`, () => {
      const html = render(lang, false);
      expect(html).toContain(t("onboarding.setup.screenTitle"));
      expect(html).toContain(t("onboarding.setup.openSettings"));
      expect(html).toContain(t("onboarding.setup.relaunch"));
      expect(html).toContain(t("onboarding.tryIt.later"));
      expect(html).not.toContain(t("onboarding.tryIt.button"));
      // The copy explains that Accessibility is optional. Only Screen Recording may
      // have a settings button here, so the two privacy panes cannot be confused.
      expect(html.split(t("onboarding.setup.openSettings"))).toHaveLength(2);
      expect(html).not.toContain(`class="card-title">${t("onboarding.setup.accessTitle")}`);
      expect(html.replaceAll("&amp;", "&")).toContain(t("onboarding.setup.screenPath"));
      expect(html).not.toContain(t("onboarding.setup.allow") + "</span>");
    });

    it(`does not offer capture while the permission check is pending (${lang})`, () => {
      const html = render(lang, null);
      expect(html).toContain(t("onboarding.setup.checkAccess"));
      expect(html).not.toContain(t("onboarding.tryIt.button"));
    });

    it(`keeps privacy choices visible on a first-run shortcut before setup (${lang})`, () => {
      const html = render(lang, false, "#screen", "macos", false);
      expect(html).toContain(t("onboarding.setup.telemetryCrash"));
      expect(html).toContain(t("onboarding.setup.telemetryStats"));
      expect(html.indexOf(t("onboarding.setup.telemetryStats"))).toBeLessThan(html.indexOf(t("onboarding.setup.screenTitle")));
      expect(html).toContain(t("onboarding.next"));
      expect(html).not.toContain(t("onboarding.tryIt.later"));
      const loading = render(lang, false, "#screen", "macos", null);
      expect(loading).toContain('disabled=""');
      expect(loading).toContain(t("common.actions.retry"));
      expect(loading).not.toContain(t("onboarding.tryIt.later"));
    });

    it(`keeps a late ScreenCaptureKit denial visible even if preflight still says yes (${lang})`, () => {
      const html = render(lang, true, "#screen-declined");
      expect(html).toContain(t("onboarding.setup.declined"));
      expect(html).toContain(t("onboarding.setup.checkAccess"));
      expect(html).not.toContain(t("onboarding.tryIt.button"));
      expect(html).not.toContain(t("onboarding.setup.granted"));
      expect(html).not.toContain("{hotkey}");
    });

    it(`offers manual capture when screen access alone is granted (${lang})`, () => {
      const html = render(lang, true);
      expect(html).toContain(t("onboarding.tryIt.button"));
      expect(html).toContain(t("onboarding.finish"));
      expect(html).not.toContain(t("onboarding.setup.openSettings"));
    });

    it(`keeps the ordinary welcome screen for fresh starts and Windows (${lang})`, () => {
      expect(render(lang, false, "")).toContain(t("onboarding.welcome.title"));
      expect(render(lang, false, "#screen", "windows")).toContain(t("onboarding.welcome.title"));
    });
  }
});
