import { afterEach, describe, expect, it, vi } from "vitest";
import type { Editor, View } from "./editor";
import { liveRegion, watchLiveRegion } from "./live";

const overlayRegion = vi.hoisted(() => vi.fn(() => Promise.resolve()));
vi.mock("../shared/ipc", () => ({ api: { overlayRegion } }));

const view = (over: Partial<View>): View =>
  ({ settled: true, scale: 1, selection: { x: 100, y: 50, w: 200, h: 120 }, ...over }) as View;

describe("live region", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
    overlayRegion.mockClear();
  });

  it("publishes the crop when the hidden WebView throttles rAF, including after a cancelled capture", () => {
    vi.useFakeTimers();
    vi.stubGlobal("window", { setTimeout, clearTimeout });
    vi.stubGlobal("requestAnimationFrame", () => 1);
    vi.stubGlobal("cancelAnimationFrame", vi.fn());
    vi.stubGlobal("MutationObserver", class { observe() {} });
    let update = () => {};
    let current = view({ captureId: 7 });
    const editor = { getView: () => current, subscribe: (fn: () => void) => (update = fn) };
    watchLiveRegion(editor as unknown as Editor, { querySelectorAll: () => [] } as unknown as HTMLElement);
    update();
    vi.advanceTimersByTime(20);
    expect(overlayRegion).toHaveBeenCalledWith(7, liveRegion(current, []));
    current = view({ captureId: 8 });
    update();
    current = view({ captureId: null, settled: false });
    update();
    vi.advanceTimersByTime(20);
    expect(overlayRegion).toHaveBeenCalledTimes(1);
    current = view({ captureId: 9 });
    update();
    vi.advanceTimersByTime(20);
    expect(overlayRegion).toHaveBeenLastCalledWith(9, liveRegion(current, []));
  });

  it("keeps the whole frame while there is no chosen area", () => {
    expect(liveRegion(view({ selection: null }), [])).toBeNull();
    // Being chosen, moved or resized.
    expect(liveRegion(view({ settled: false }), [])).toBeNull();
  });

  it("keeps the area with a band for its handles, and the controls with their corners", () => {
    const toolbar = { x: 100, y: 180, w: 300, h: 40, r: 10 };
    expect(liveRegion(view({}), [toolbar])).toEqual([
      { x: 92, y: 42, w: 216, h: 136, r: 0 },
      { x: 100, y: 180, w: 300, h: 40, r: 10 },
    ]);
  });

  it("covers fractional CSS boxes in physical px on a scaled monitor", () => {
    const region = liveRegion(view({ scale: 1.5, selection: { x: 10.2, y: 10, w: 20, h: 20 } }), [{ x: 0.5, y: 0.5, w: 10.1, h: 9, r: 999 }]);
    expect(region).toEqual([
      { x: 3, y: 3, w: 55, h: 54, r: 0 },
      // A pill: the radius stops at half the height.
      { x: 0, y: 0, w: 16, h: 15, r: 7 },
    ]);
  });
});
