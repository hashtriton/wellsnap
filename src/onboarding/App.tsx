// First-run onboarding: three short steps, Esc closes on any of them.
import { useCallback, useEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { AppMark } from "../assets/AppMark";
import { useI18n, type TFunction } from "../shared/i18n";
import { api, events, type AppInfo, type CrashMode, type HotkeyStatus, type Platform, type Settings } from "../shared/ipc";
import { useThemeSync } from "../shared/theme";
import { ConflictCard, useConflicts } from "../shared/ui/ConflictCard";
import { alternativeKey, blockedText, captureAdvice } from "../shared/ui/conflicts";
import { Button, Keys, Notice, Row, Switch } from "../shared/ui/controls";
import { useAppInfo, useSettings, type SettingsPatch } from "../shared/ui/hooks";
import { defaultHotkeys, formatAccelerator, guessPlatform } from "../shared/ui/hotkey";
import { Icon, type IconName } from "../shared/ui/icons";
import { PrintScreenCard } from "../shared/ui/PrintScreenCard";

const STEPS = 3;

export function App() {
  useThemeSync();
  const { t } = useI18n();
  const { settings, update, retry } = useSettings();
  const { info, refresh, recheckScreen } = useAppInfo();
  const platform = info?.platform ?? guessPlatform(navigator.userAgent);
  const accessHash = platform === "macos" ? window.location.hash : "";
  const [declined, setDeclined] = useState(accessHash === "#screen-declined");
  const [requested, setRequested] = useState(declined || accessHash === "#screen");
  const [page, setPage] = useState<number | "recovery">(requested ? "recovery" : 0);
  // A shortcut can be pressed on the welcome page before the privacy choices have loaded.
  const step = page === "recovery" ? (settings?.onboardingDone ? 2 : 1) : page;
  const finished = useRef(false);
  const headingRef = useRef<HTMLHeadingElement>(null);
  const hotkey = settings?.captureHotkey ?? defaultHotkeys(platform).capture;

  const finish = useCallback(() => {
    if (finished.current) return;
    finished.current = true;
    api.onboardingComplete().catch(() => {
      finished.current = false;
    });
  }, []);

  // The core mirrors the document title into the native title bar, taskbar and Alt+Tab.
  const title = t("onboarding.windowTitle");
  useEffect(() => {
    document.title = title;
  }, [title]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        finish();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [finish]);

  const go = useCallback((next: number | "recovery") => {
    setPage((prev) => next === "recovery" && prev === 2 ? prev : next);
    requestAnimationFrame(() => headingRef.current?.focus());
  }, []);

  useEffect(() => {
    if (platform !== "macos") return;
    const unlisten = events.onScreenAccessNeeded((lateDenial) => {
      setRequested(true);
      setDeclined(lateDenial);
      recheckScreen();
      go("recovery");
    });
    return () => { unlisten.then((f) => f()); };
  }, [go, platform, recheckScreen]);

  // Keep the privacy switches first on the setup page. A failed shortcut or a skipped
  // permission should lead straight to screen access, without requiring Accessibility.
  const waitingForSetup = step === 1 && platform === "macos" && (!settings || !info);
  const needsAccess = step === 2 && platform === "macos" && (declined || !info?.screenPermission);
  const screenCard = platform === "macos" && (
    <ScreenAccess
      t={t}
      info={info}
      hotkey={formatAccelerator(hotkey, platform)}
      requested={requested}
      declined={declined}
      onRequest={() => setRequested(true)}
      check={() => {
        setDeclined(false);
        recheckScreen();
      }}
    />
  );

  return (
    <div className="onb">
      <header className="onb-top">
        <div className="onb-dots" aria-hidden="true">
          {Array.from({ length: STEPS }, (_, i) => (
            <span key={i} className={i === step ? "onb-dot onb-dot-on" : i < step ? "onb-dot onb-dot-done" : "onb-dot"} />
          ))}
        </div>
        <span className="onb-progress">{t("onboarding.progress", { step: step + 1, total: STEPS })}</span>
      </header>

      <main className="onb-body" key={needsAccess ? "access" : step}>
        {step === 0 && <Welcome t={t} platform={platform} hotkey={hotkey} headingRef={headingRef} />}
        {waitingForSetup && (
          <section className="onb-setup">
            <h1 ref={headingRef} tabIndex={-1}>{t("onboarding.setup.title")}</h1>
            <p className="onb-lead" role="status">{t("onboarding.setup.waiting")}</p>
            <div className="onb-stack">
              <Button icon="refresh" onClick={() => {
                if (!settings) retry();
                if (!info) refresh();
              }}>{t("common.actions.retry")}</Button>
            </div>
          </section>
        )}
        {step === 1 && !waitingForSetup && (
          <Setup
            t={t} platform={platform} settings={settings} update={update} info={info}
            refresh={refresh} headingRef={headingRef} screenCard={screenCard}
          />
        )}
        {needsAccess && (
          <section className="onb-setup">
            <h1 ref={headingRef} tabIndex={-1}>{t("onboarding.tryIt.accessTitle")}</h1>
            <div className="onb-stack">{screenCard}</div>
          </section>
        )}
        {step === 2 && !needsAccess && <TryIt t={t} platform={platform} hotkey={hotkey} status={info?.hotkeys} headingRef={headingRef} />}
      </main>

      <footer className="onb-foot">
        <span className="onb-esc">{t("onboarding.escHint")}</span>
        <div className="onb-nav">
          {step > 0 && (
            <Button variant="ghost" icon="chevronLeft" onClick={() => go(step - 1)}>
              {t("onboarding.back")}
            </Button>
          )}
          {step < STEPS - 1 ? (
            <Button variant="primary" disabled={waitingForSetup} onClick={() => go(step + 1)}>
              {t("onboarding.next")}
            </Button>
          ) : needsAccess ? (
            <Button onClick={finish}>{t("onboarding.tryIt.later")}</Button>
          ) : (
            <Button variant="primary" icon="check" onClick={finish}>
              {t("onboarding.finish")}
            </Button>
          )}
        </div>
      </footer>
    </div>
  );
}

type HeadingRef = RefObject<HTMLHeadingElement | null>;

function Welcome({ t, platform, hotkey, headingRef }: { t: TFunction; platform: Platform; hotkey: string; headingRef: HeadingRef }) {
  const flow: { icon: IconName; title: string; desc: string }[] = [
    {
      icon: "capture",
      title: t("onboarding.welcome.step1", { hotkey: formatAccelerator(hotkey, platform) }),
      desc: t("onboarding.welcome.step1Desc"),
    },
    { icon: "arrow", title: t("onboarding.welcome.step2"), desc: t("onboarding.welcome.step2Desc") },
    {
      icon: "message",
      title: t("onboarding.welcome.step3"),
      desc: t("onboarding.welcome.step3Desc", { paste: formatAccelerator(platform === "macos" ? "Cmd+V" : "Ctrl+V", platform) }),
    },
  ];
  return (
    <section className="onb-welcome">
      <AppMark size={68} />
      <h1 ref={headingRef} tabIndex={-1}>
        {t("onboarding.welcome.title")}
      </h1>
      <p className="onb-lead">{t("onboarding.welcome.promise")}</p>
      <ol className="onb-flow">
        {flow.map((f, i) => (
          <li key={i}>
            <span className="onb-flow-num">{i + 1}</span>
            <Icon name={f.icon} size={22} className="onb-flow-icon" />
            <strong>{f.title}</strong>
            <span>{f.desc}</span>
          </li>
        ))}
      </ol>
    </section>
  );
}

function Setup({
  t,
  platform,
  settings,
  update,
  info,
  refresh,
  headingRef,
  screenCard,
}: {
  t: TFunction;
  platform: Platform;
  settings: Settings | null;
  update: (patch: SettingsPatch) => Promise<boolean>;
  info: AppInfo | null;
  refresh: () => void;
  headingRef: HeadingRef;
  screenCard: ReactNode;
}) {
  const mac = platform === "macos";
  return (
    <section className="onb-setup">
      <h1 ref={headingRef} tabIndex={-1}>
        {t("onboarding.setup.title")}
      </h1>
      <p className="onb-lead">{t("onboarding.setup.lead")}</p>
      <div className="onb-stack">
        {settings && info?.telemetry && <TelemetryCard t={t} settings={settings} update={update} />}
        {mac ? <>{screenCard}<AccessibilityCard t={t} info={info} /></> : <PrintScreenCard t={t} />}
        {!mac && <SetupConflicts t={t} platform={platform} settings={settings} status={info?.hotkeys} update={update} refresh={refresh} />}
        {settings && (
          <div className="card onb-row-card">
            <Row label={mac ? t("onboarding.setup.autostartMac") : t("onboarding.setup.autostart")} description={t("onboarding.setup.autostartDesc")}>
              {({ labelId, descId }) => (
                <Switch labelledBy={labelId} describedBy={descId} checked={settings.autostart} onChange={(autostart) => update({ autostart })} />
              )}
            </Row>
          </div>
        )}
        <div className="card">
          <div className="card-head">
            <span className="card-icon">
              <Icon name="tray" />
            </span>
            <h3 className="card-title">{t("onboarding.setup.trayTitle")}</h3>
          </div>
          <p className="card-text">{mac ? t("onboarding.setup.menuBar") : t("onboarding.setup.tray")}</p>
          {!mac && <p className="card-text">{t("onboarding.setup.trayWin11")}</p>}
        </div>
      </div>
    </section>
  );
}

/** Windows: another screenshot tool holding the capture key, with its steps, "Check again" and a free key. */
function SetupConflicts({
  t,
  platform,
  settings,
  status,
  update,
  refresh,
}: {
  t: TFunction;
  platform: Platform;
  settings: Settings | null;
  status: HotkeyStatus | undefined;
  update: (patch: SettingsPatch) => Promise<boolean>;
  refresh: () => void;
}) {
  const defaults = defaultHotkeys(platform);
  const hotkey = settings?.captureHotkey ?? defaults.capture;
  const [saving, setSaving] = useState(false);
  const [saveFailed, setSaveFailed] = useState(false);
  const conflicts = useConflicts(platform, hotkey);
  const advice = captureAdvice({ hotkey, status, printScreen: conflicts.printScreen, report: conflicts.report, platform });
  const recheck = async () => {
    try {
      await api.hotkeysRecheck();
    } catch {
      // The card follows the status the core publishes, which also rescans the conflicts.
    }
    refresh();
  };
  const switchTo = async (captureHotkey: string) => {
    setSaving(true);
    setSaveFailed(false);
    try {
      setSaveFailed(!(await update({ captureHotkey })));
    } finally {
      setSaving(false);
    }
  };
  return (
    <>
      <ConflictCard
        t={t}
        platform={platform}
        hotkey={hotkey}
        advice={advice}
        printScreen={conflicts.printScreen}
        fix={{
          alternative: alternativeKey(advice, conflicts.report, [hotkey, settings?.smartPasteHotkey ?? defaults.smartPaste], platform),
          busy: saving,
          onRecheck: recheck,
          onUseAlternative: (accelerator) => void switchTo(accelerator),
        }}
      />
      {saveFailed && <Notice tone="error">{t("settings.hotkeys.saveFailed")}</Notice>}
    </>
  );
}

/**
 * Crash reports and statistics are on by default; nothing is sent before onboarding closes, so this card is where
 * every user sees both switches first: it comes first and stays compact, so both fit above the fold of the 640x520
 * window. The crash switch turns "never" on and off; on again, it brings back the mode that was on before ("always",
 * or "ask" chosen in Settings).
 */
function TelemetryCard({
  t,
  settings,
  update,
}: {
  t: TFunction;
  settings: Settings;
  update: (patch: SettingsPatch) => Promise<boolean>;
}) {
  const lastOn = useRef<CrashMode>("always");
  useEffect(() => {
    if (settings.crashReports !== "never") lastOn.current = settings.crashReports;
  }, [settings.crashReports]);
  return (
    <div className="card onb-telemetry">
      <div className="card-head">
        <span className="card-icon">
          <Icon name="shield" />
        </span>
        <h3 className="card-title">{t("onboarding.setup.telemetryTitle")}</h3>
        <button type="button" className="link-btn" onClick={() => api.openSettings("privacy").catch(() => undefined)}>
          {t("onboarding.setup.telemetryDetails")}
        </button>
      </div>
      <p className="card-text">{t("onboarding.setup.telemetryText")}</p>
      <Row label={t("onboarding.setup.telemetryCrash")}>
        {({ labelId }) => (
          <Switch
            labelledBy={labelId}
            checked={settings.crashReports !== "never"}
            onChange={(on) => update({ crashReports: on ? lastOn.current : "never" })}
          />
        )}
      </Row>
      <Row label={t("onboarding.setup.telemetryStats")}>
        {({ labelId }) => (
          <Switch labelledBy={labelId} checked={settings.usageStats} onChange={(usageStats) => update({ usageStats })} />
        )}
      </Row>
    </div>
  );
}

function ScreenAccess({
  t,
  info,
  hotkey,
  requested,
  declined,
  onRequest,
  check,
}: {
  t: TFunction;
  info: AppInfo | null;
  hotkey: string;
  requested: boolean;
  declined: boolean;
  onRequest: () => void;
  check: () => void;
}) {
  const [asking, setAsking] = useState(false);
  const [settingsFailed, setSettingsFailed] = useState(false);
  const [restartFailed, setRestartFailed] = useState(false);
  const allow = async () => {
    setAsking(true);
    try {
      await api.requestScreenPermission();
    } catch {
      // The manual settings path remains available if macOS cannot show a prompt.
    } finally {
      onRequest();
      setAsking(false);
      check();
    }
  };
  const openSettings = async () => {
    onRequest();
    setSettingsFailed(false);
    try {
      await api.openSystemSettings("screen");
    } catch {
      setSettingsFailed(true);
    }
  };
  return (
    <div className="card">
      <div className="card-head">
        <span className="card-icon">
          <Icon name="capture" />
        </span>
        <h3 className="card-title">{t("onboarding.setup.screenTitle")}</h3>
        {info && !declined && <Status ok={info.screenPermission} t={t} />}
      </div>
      <p className="card-text">{t(declined ? "onboarding.setup.declined" : "onboarding.setup.screenDesc")}</p>
      {info?.screenPermission && !declined && <p className="card-note">{t("onboarding.setup.monthly")}</p>}
      {(!info?.screenPermission || declined) && (
        <>
          <div className="card-actions">
            {info && !requested && (
              <Button variant="primary" busy={asking} onClick={allow}>
                {t("onboarding.setup.allow")}
              </Button>
            )}
            <Button variant={requested ? "primary" : "secondary"} icon="external" onClick={openSettings}>
              {t("onboarding.setup.openSettings")}
            </Button>
            {(requested || !info) && (
              <Button icon="refresh" onClick={check}>{t("onboarding.setup.checkAccess")}</Button>
            )}
          </div>
          {settingsFailed && <Notice tone="error">{t("onboarding.setup.settingsFailed")}</Notice>}
          <p className="card-note">{t("onboarding.setup.screenPath")}</p>
          <p className="card-note">{t("onboarding.setup.relaunchHint", { hotkey })}</p>
          <Button variant="ghost" size="s" icon="refresh" onClick={() => api.relaunch().catch(() => setRestartFailed(true))}>
            {t("onboarding.setup.relaunch")}
          </Button>
          {restartFailed && <Notice tone="error">{t("onboarding.setup.restartFailed")}</Notice>}
        </>
      )}
    </div>
  );
}

function AccessibilityCard({ t, info }: { t: TFunction; info: AppInfo | null }) {
  return (
    <div className="card">
      <div className="card-head">
        <span className="card-icon">
          <Icon name="keyboard" />
        </span>
        <h3 className="card-title">
          {t("onboarding.setup.accessTitle")} <span className="card-optional">{t("onboarding.setup.optional")}</span>
        </h3>
        {info && <Status ok={info.inputPermission} t={t} />}
      </div>
      <p className="card-text">{t("onboarding.setup.accessDesc", { paste: formatAccelerator("Cmd+V", "macos") })}</p>
      {info && !info.inputPermission && (
        <div className="card-actions">
          <Button icon="external" onClick={() => api.openSystemSettings("accessibility").catch(() => undefined)}>
            {t("onboarding.setup.openSettings")}
          </Button>
        </div>
      )}
    </div>
  );
}

function Status({ ok, t }: { ok: boolean; t: TFunction }) {
  return (
    <span className={ok ? "pill pill-ok" : "pill pill-off"}>
      <Icon name={ok ? "check" : "alert"} size={13} />
      {ok ? t("onboarding.setup.granted") : t("onboarding.setup.notGranted")}
    </span>
  );
}

function TryIt({
  t,
  platform,
  hotkey,
  status,
  headingRef,
}: {
  t: TFunction;
  platform: Platform;
  hotkey: string;
  status: HotkeyStatus | undefined;
  headingRef: HeadingRef;
}) {
  const [busy, setBusy] = useState(false);
  const conflicts = useConflicts(platform, hotkey);
  const advice = captureAdvice({ hotkey, status, printScreen: conflicts.printScreen, report: conflicts.report, platform });
  // "Press PrtSc" would open another app or nothing at all: say why and offer the button instead.
  const blocked = blockedText(advice, formatAccelerator(hotkey, platform), t);
  const capture = async () => {
    setBusy(true);
    try {
      await api.startCapture();
    } catch {
      // A failed capture shows its own notice from the core.
    } finally {
      setBusy(false);
    }
  };
  const tips: { keys: string; text: string }[] = [
    { keys: "A", text: t("onboarding.tryIt.tipArrow") },
    { keys: "N", text: t("onboarding.tryIt.tipMark") },
    { keys: platform === "macos" ? "Cmd+C" : "Ctrl+C", text: t("onboarding.tryIt.tipCopy") },
  ];
  const [before, after] = t("onboarding.tryIt.press", { hotkey: "\u0000" }).split("\u0000");
  return (
    <section className="onb-try">
      <h1 ref={headingRef} tabIndex={-1}>
        {t("onboarding.tryIt.title")}
      </h1>
      {blocked ? (
        <div className="onb-snipping">
          <Notice tone="info">{blocked}</Notice>
        </div>
      ) : (
        <>
          <p className="onb-press">
            {before}
            <Keys accelerator={hotkey} platform={platform} />
            {after}
          </p>
          <span className="onb-or">{t("onboarding.tryIt.or")}</span>
        </>
      )}
      <Button variant="primary" icon="capture" busy={busy} onClick={capture}>
        {t("onboarding.tryIt.button")}
      </Button>
      <div className="onb-tips">
        <h2>{t("onboarding.tryIt.tipsTitle")}</h2>
        <ul>
          {tips.map((tip) => (
            <li key={tip.keys}>
              <Keys accelerator={tip.keys} platform={platform} size="s" />
              <span>{tip.text}</span>
            </li>
          ))}
        </ul>
      </div>
      <p className="onb-ready">{platform === "macos" ? t("onboarding.tryIt.readyMac") : t("onboarding.tryIt.readyWindows")}</p>
    </section>
  );
}
