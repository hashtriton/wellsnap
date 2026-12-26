// Live settings and app info for the regular windows (settings, onboarding).
import { useCallback, useEffect, useRef, useState } from "react";
import { api, events, type AppInfo, type Settings } from "../ipc";

export type SettingsPatch = Parameters<typeof api.updateSettings>[0];

/** Settings mirrored from the core; `update` applies a patch right away and reports success. */
export function useSettings(): { settings: Settings | null; update: (patch: SettingsPatch) => Promise<boolean>; retry: () => void } {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let alive = true;
    // A settings:changed event may have arrived after we started reading.
    api.getSettings().then((s) => alive && setSettings((current) => current ?? s)).catch(() => undefined);
    return () => { alive = false; };
  }, [attempt]);
  useEffect(() => {
    const unlisten = events.onSettingsChanged((s) => setSettings(s));
    return () => { unlisten.then((f) => f()); };
  }, []);
  const update = useCallback(async (patch: SettingsPatch) => {
    try {
      setSettings(await api.updateSettings(patch));
      return true;
    } catch {
      setSettings(await api.getSettings().catch(() => null));
      return false;
    }
  }, []);
  return { settings, update, retry: () => setAttempt((n) => n + 1) };
}

/** App info, refreshed when the window gets focus again (the user may return from system settings). */
export function useAppInfo(): { info: AppInfo | null; refresh: () => void; recheckScreen: () => void } {
  const [info, setInfo] = useState<AppInfo | null>(null);
  const alive = useRef(true);
  const lastRead = useRef(0);
  const refresh = useCallback(() => {
    const read = ++lastRead.current;
    api
      .getAppInfo()
      .then((i) => alive.current && lastRead.current === read && setInfo(i))
      .catch(() => undefined);
  }, []);
  const recheckScreen = useCallback(() => {
    // A native denial invalidates a previous grant even if the new query fails.
    setInfo((prev) => (prev ? { ...prev, screenPermission: false } : prev));
    refresh();
  }, [refresh]);
  useEffect(() => {
    alive.current = true;
    refresh();
    const unlisten = events.onHotkeysStatus((hotkeys) => setInfo((prev) => (prev ? { ...prev, hotkeys } : prev)));
    window.addEventListener("focus", refresh);
    return () => {
      alive.current = false;
      window.removeEventListener("focus", refresh);
      unlisten.then((f) => f());
    };
  }, [refresh]);
  return { info, refresh, recheckScreen };
}
