// Editor behaviour against a minimal DOM stand-in (the tests run in node): key auto-repeat, focus on canvas
// clicks, failed finish, ready reporting and callouts outside the selection.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { PreparePayload, Settings } from "../shared/ipc";
import type { Editor as EditorType } from "./editor";

const api = vi.hoisted(() => ({
  overlayReady: vi.fn(() => Promise.resolve()),
  overlayRegion: vi.fn(() => Promise.resolve()),
  overlayCancel: vi.fn(() => Promise.resolve()),
  overlayFinish: vi.fn((): Promise<void> => Promise.resolve()),
  overlayCopyFrame: vi.fn((): Promise<void> => Promise.resolve()),
  logMetric: vi.fn(() => Promise.resolve()),
  updateSettings: vi.fn(() => Promise.resolve()),
}));
vi.mock("../shared/ipc", () => ({ api }));
vi.mock("./frame", () => ({ drawFrame: vi.fn() }));

type Listener = (e: unknown) => void;

function listeners() {
  const map = new Map<string, Listener[]>();
  return {
    add: (type: string, fn: Listener) => map.set(type, [...(map.get(type) ?? []), fn]),
    fire: (type: string, e: unknown) => map.get(type)?.forEach((fn) => fn(e)),
  };
}

/** 2D context that accepts every call; reads that the editor uses return plausible values. */
function fakeContext(): unknown {
  const props: Record<string, unknown> = {
    measureText: (text: string) => ({ width: text.length * 7 }),
    getImageData: (_x: number, _y: number, w: number, h: number) => ({ data: new Uint8ClampedArray(w * h * 4) }),
  };
  return new Proxy(props, {
    get: (target, name: string) => (name in target ? target[name] : () => {}),
    set: (target, name: string, value) => {
      target[name] = value;
      return true;
    },
  });
}

class FakeCanvas {
  width = 1;
  height = 1;
  style = { cursor: "" };
  events = listeners();
  getContext = () => fakeContext();
  addEventListener = (type: string, fn: Listener) => this.events.add(type, fn);
  setPointerCapture() {}
  releasePointerCapture() {}
  hasPointerCapture = () => false;
}

class FakeOffscreenCanvas {
  getContext = () => fakeContext();
  convertToBlob = async () => ({ arrayBuffer: async () => new ArrayBuffer(4) });
}

class FakeElement {
  blur = vi.fn();
}
class FakeButton extends FakeElement {}
class FakeInput extends FakeElement {}
class FakeTextArea extends FakeElement {}

let windowEvents = listeners();
let frames: FrameRequestCallback[] = [];
const doc = { activeElement: null as unknown, createElement: () => new FakeCanvas() };

function flushFrames(): void {
  const run = frames;
  frames = [];
  run.forEach((cb) => cb(0));
}

const payload: PreparePayload = {
  captureId: 1,
  label: "overlay-0",
  monitor: { id: "0", name: "Test", x: 0, y: 0, width: 800, height: 600, scale: 1 },
  transport: "shared",
  framePath: "",
  width: 800,
  height: 600,
  setLetter: null,
  setCount: 0,
  setFull: false,
  captureMs: 1,
};

let Editor: typeof EditorType;
let canvas: FakeCanvas;
let editor: EditorType;

const pointer = (x: number, y: number) => ({ button: 0, clientX: x, clientY: y, pointerId: 1, shiftKey: false, preventDefault() {} });

function drag(from: [number, number], to: [number, number]): void {
  canvas.events.fire("pointerdown", pointer(...from));
  canvas.events.fire("pointermove", pointer(...to));
  canvas.events.fire("pointerup", pointer(...to));
}

function key(code: string, repeat = false, keyName = code, extra: { shiftKey?: boolean; ctrlKey?: boolean; target?: unknown } = {}): void {
  windowEvents.fire("keydown", {
    code,
    key: keyName,
    repeat,
    ctrlKey: false,
    metaKey: false,
    shiftKey: false,
    altKey: false,
    target: {},
    preventDefault() {},
    ...extra,
  });
}

/** A press and a release without moves in between; `upAt` is where the release lands. */
function click(x: number, y: number, upAt: [number, number] = [x, y]): void {
  canvas.events.fire("pointerdown", pointer(x, y));
  canvas.events.fire("pointerup", pointer(...upAt));
}

/** What the browser sends for a double-click: two clicks, then the dblclick. `jitter` shifts the first release. */
function dblclick(x: number, y: number, jitter = 0): void {
  click(x, y, [x + jitter, y]);
  click(x, y);
  canvas.events.fire("dblclick", { clientX: x, clientY: y });
}

beforeEach(async () => {
  vi.useFakeTimers();
  windowEvents = listeners();
  frames = [];
  doc.activeElement = null;
  vi.stubGlobal("navigator", { platform: "Win32", userAgent: "" });
  vi.stubGlobal("document", doc);
  vi.stubGlobal("window", {
    innerWidth: 800,
    innerHeight: 600,
    devicePixelRatio: 1,
    addEventListener: windowEvents.add,
    setTimeout: (fn: () => void, ms?: number) => setTimeout(fn, ms),
    clearTimeout: (id?: number) => clearTimeout(id),
  });
  vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => frames.push(cb));
  vi.stubGlobal("cancelAnimationFrame", () => {});
  vi.stubGlobal("OffscreenCanvas", FakeOffscreenCanvas);
  vi.stubGlobal("HTMLButtonElement", FakeButton);
  vi.stubGlobal("HTMLInputElement", FakeInput);
  vi.stubGlobal("HTMLTextAreaElement", FakeTextArea);
  Object.values(api).forEach((fn) => fn.mockClear());
  ({ Editor } = await import("./editor"));
  canvas = new FakeCanvas();
  editor = new Editor(canvas as unknown as HTMLCanvasElement);
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

/** Frame shown, selection 100..300, one plain rectangle drawn with the rect tool (still active). */
function withAnnotation(): void {
  editor.onFrame(payload, new Uint8ClampedArray(0));
  drag([100, 100], [300, 300]);
  editor.setTool("rect");
  drag([150, 150], [250, 250]);
  // The caption input that opens after drawing, closed empty: the rectangle stays plain.
  editor.closeInput();
  expect(editor.getView()).toMatchObject({ canUndo: true, input: null, markCount: 0 });
}

describe("ready reporting", () => {
  it("keeps the next frame when an older reset is delayed, and rejects a late cancelled frame", () => {
    editor.onFrame({ ...payload, captureId: 8 }, new Uint8ClampedArray(0));
    editor.reset(7);
    expect(editor.getView().captureId).toBe(8);
    editor.reset(8);
    expect(editor.getView().captureId).toBeNull();
    editor.onFrame({ ...payload, captureId: 8 }, new Uint8ClampedArray(0));
    expect(editor.getView().captureId).toBeNull();
    editor.onFrame({ ...payload, captureId: 9 }, new Uint8ClampedArray(0));
    expect(editor.getView().captureId).toBe(9);
  });

  it("reports ready after the new frame is committed, not synchronously", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    expect(api.overlayReady).not.toHaveBeenCalled();
    flushFrames();
    vi.advanceTimersByTime(0);
    expect(api.overlayReady).toHaveBeenCalledTimes(1);
    expect(api.overlayReady).toHaveBeenCalledWith(1);
    vi.advanceTimersByTime(100);
    expect(api.overlayReady).toHaveBeenCalledTimes(1);
  });

  it("reports ready from the fallback timer when no frame comes", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    vi.advanceTimersByTime(49);
    expect(api.overlayReady).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(api.overlayReady).toHaveBeenCalledTimes(1);
    flushFrames();
    vi.advanceTimersByTime(0);
    expect(api.overlayReady).toHaveBeenCalledTimes(1);
  });

  it("does not report a frame that was reset before it was shown", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    editor.reset();
    flushFrames();
    vi.advanceTimersByTime(100);
    expect(api.overlayReady).not.toHaveBeenCalled();
  });
});

describe("full screen hotkey", () => {
  it("only sends the full-screen region after the window is shown, even if rAF is throttled", async () => {
    const { watchLiveRegion } = await import("./live");
    vi.stubGlobal("MutationObserver", class { observe() {} });
    let acknowledge!: () => void;
    const ready = new Promise<void>((resolve) => (acknowledge = resolve));
    api.overlayReady.mockImplementationOnce(() => ready);
    watchLiveRegion(editor, { querySelectorAll: () => [] } as unknown as HTMLElement);
    editor.onFrame({ ...payload, selectAll: true }, new Uint8ClampedArray(0));
    vi.advanceTimersByTime(60);
    expect(api.overlayReady).toHaveBeenCalledOnce();
    expect(api.overlayRegion).not.toHaveBeenCalled();
    acknowledge();
    await ready;
    vi.advanceTimersByTime(20);
    expect(api.overlayRegion).toHaveBeenCalledWith(1, [{ x: -8, y: -8, w: 816, h: 616, r: 0 }]);
  });

  it("opens with the whole monitor selected", () => {
    editor.onFrame({ ...payload, selectAll: true }, new Uint8ClampedArray(0));
    expect(editor.getView().selection).toMatchObject({ x: 0, y: 0, w: 800, h: 600 });
    expect(editor.getView().settled).toBe(true);
    // Drawing works at once, inside the selection.
    editor.setTool("rect");
    drag([150, 150], [250, 250]);
    editor.closeInput();
    expect(editor.getView().canUndo).toBe(true);
  });

  it("leaves the other monitors to select an area as usual", () => {
    editor.onFrame({ ...payload, selectAll: false }, new Uint8ClampedArray(0));
    expect(editor.getView().selection).toBeNull();
    editor.onFrame(payload, new Uint8ClampedArray(0));
    expect(editor.getView().selection).toBeNull();
  });
});

describe("key auto-repeat", () => {
  it("does not let a held Esc walk on to discarding the snapshot", () => {
    withAnnotation();
    key("Escape");
    expect(editor.getView().tool).toBe("select");
    for (let i = 0; i < 20; i++) key("Escape", true);
    expect(editor.getView().armed).toBe(false);
    expect(api.overlayCancel).not.toHaveBeenCalled();
    key("Escape");
    expect(editor.getView().armed).toBe(true);
    key("Escape", true);
    expect(api.overlayCancel).not.toHaveBeenCalled();
    key("Escape");
    expect(api.overlayCancel).toHaveBeenCalledTimes(1);
    expect(api.overlayCancel).toHaveBeenCalledWith(payload.captureId);
  });

  it("does not finish on a held Enter", () => {
    withAnnotation();
    key("Enter", true);
    expect(editor.getView().busy).toBeNull();
    expect(api.overlayFinish).not.toHaveBeenCalled();
  });

  it("still repeats nudges", () => {
    withAnnotation();
    const before = editor.getView().selection!;
    key("ArrowRight");
    key("ArrowRight", true);
    key("ArrowRight", true);
    expect(editor.getView().selection!.x).toBe(before.x + 3);
  });
});

describe("typed callout numbers", () => {
  const digit = (d: number) => key(`Digit${d}`, false, String(d));
  /** Opens the selected callout's input to read its badge label, then closes it again. */
  const labelOfSelected = () => {
    key("Enter");
    const label = editor.getView().input?.label;
    editor.closeInput();
    return label;
  };
  /** A mark placed with the Callout tool, its input closed with a comment. */
  const placeMark = (x: number, y: number) => {
    click(x, y);
    editor.setInputValue("c");
    editor.submitInput();
  };

  beforeEach(() => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    drag([100, 100], [400, 400]);
    editor.setTool("mark");
  });

  it("set the number of the selected callout, and the next one continues from it", () => {
    placeMark(150, 150);
    click(150, 150);
    digit(9);
    expect(labelOfSelected()).toBe("9");
    click(250, 250);
    expect(editor.getView().input?.label).toBe("10");
    editor.setInputValue("c");
    editor.submitInput();
    click(150, 150);
    digit(1);
    click(300, 300);
    expect(editor.getView().input?.label).toBe("2");
  });

  it("join two quick digits in one undo step", () => {
    placeMark(150, 150);
    click(150, 150);
    digit(1);
    digit(2);
    expect(labelOfSelected()).toBe("12");
    editor.undo();
    click(150, 150);
    expect(labelOfSelected()).toBe("1");
  });

  it("start over after a pause, and ignore a lone 0", () => {
    placeMark(150, 150);
    click(150, 150);
    const now = vi.spyOn(performance, "now").mockReturnValue(1000);
    digit(0);
    digit(4);
    now.mockReturnValue(2500);
    digit(7);
    now.mockRestore();
    expect(labelOfSelected()).toBe("7");
  });

  it("leave no empty undo step when typed back to the number it had", () => {
    placeMark(150, 150);
    click(150, 150);
    const now = vi.spyOn(performance, "now").mockReturnValue(1000);
    digit(1);
    digit(2);
    now.mockReturnValue(3000);
    digit(1);
    digit(2);
    now.mockRestore();
    expect(labelOfSelected()).toBe("12");
    editor.undo();
    click(150, 150);
    expect(labelOfSelected()).toBe("1");
  });

  it("are ignored while the callout is dragged", () => {
    placeMark(150, 150);
    click(150, 150);
    canvas.events.fire("pointerdown", pointer(150, 150));
    canvas.events.fire("pointermove", pointer(170, 170));
    digit(5);
    canvas.events.fire("pointerup", pointer(170, 170));
    click(170, 170);
    expect(labelOfSelected()).toBe("1");
    editor.undo();
    click(150, 150);
    expect(labelOfSelected()).toBe("1");
  });

  it("do nothing without a selected callout", () => {
    placeMark(150, 150);
    digit(5);
    click(150, 150);
    expect(labelOfSelected()).toBe("1");
  });
});

describe("comment bubbles", () => {
  const hover = (x: number, y: number) => {
    canvas.events.fire("pointermove", pointer(x, y));
    return canvas.style.cursor;
  };

  /** A mark at (150, 150) commented "hello": its bubble is right of the badge, across (195, 150). */
  function commentedMark(): void {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    drag([100, 100], [400, 400]);
    editor.setTool("mark");
    click(150, 150);
    editor.setInputValue("hello");
    editor.submitInput();
    expect(editor.getView()).toMatchObject({ input: null, markCount: 1 });
  }

  it("move with the mouse in one undo step, and no mark is added", () => {
    commentedMark();
    expect(hover(195, 150)).toBe("move");
    drag([195, 150], [195, 250]);
    expect(editor.getView().markCount).toBe(1);
    expect(hover(195, 150)).toBe("crosshair");
    expect(hover(195, 250)).toBe("move");
    editor.undo();
    expect(hover(195, 150)).toBe("move");
    expect(hover(195, 250)).toBe("crosshair");
    expect(editor.getView().markCount).toBe(1);
  });

  it("stay where they were seen after being dragged past the selection", () => {
    commentedMark();
    drag([195, 150], [195, 590]);
    // Held at the bottom of the selection (400 - 4).
    expect(hover(195, 380)).toBe("move");
    // A taller selection does not let it fly on to where the pointer was let go.
    drag([250, 400], [250, 595]);
    expect(hover(195, 380)).toBe("move");
    expect(hover(195, 575)).toBe("crosshair");
  });

  it("open their comment on a double-click", () => {
    commentedMark();
    dblclick(195, 150);
    expect(editor.getView().input).toMatchObject({ kind: "mark", value: "hello" });
    expect(editor.getView().markCount).toBe(1);
  });
});

describe("toolbar corner", () => {
  it("follows the corner where the selection drag ended", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    drag([300, 300], [100, 120]);
    expect(editor.getView().corner).toEqual({ right: false, bottom: false });
    drag([150, 50], [400, 260]);
    expect(editor.getView().corner).toEqual({ right: true, bottom: true });
  });

  it("takes from a resize only the axes its handle moved", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    drag([100, 100], [300, 300]);
    // The right edge dragged past the left one: the pointer ends on the left, the bottom stays.
    drag([300, 200], [40, 200]);
    expect(editor.getView().selection).toMatchObject({ x: 40, w: 60 });
    expect(editor.getView().corner).toEqual({ right: false, bottom: true });
  });

  it("starts at the bottom-right for every capture", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    drag([300, 300], [100, 100]);
    editor.onFrame(payload, new Uint8ClampedArray(0));
    expect(editor.getView().corner).toEqual({ right: true, bottom: true });
  });
});

describe("canvas click", () => {
  it("takes the focus away from a toolbar button", () => {
    withAnnotation();
    const button = new FakeButton();
    doc.activeElement = button;
    drag([160, 160], [170, 170]);
    expect(button.blur).toHaveBeenCalled();
  });
});

describe("native selection hand-off", () => {
  const area = { captureId: 1, x: 120, y: 180, w: 360, h: 240, endX: 120, endY: 180 };
  const copy = { captureId: 1, code: "KeyC", ctrlKey: true, shiftKey: false, expectedCrop: [120, 180, 360, 240] as const };

  it("accepts Ctrl+A at the idle hand-off without allowing an unbounded copy", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    editor.adoptShortcut({ ...copy, code: "KeyA", expectedCrop: null });
    expect(editor.getView().selection).toEqual({ x: 0, y: 0, w: 800, h: 600 });
    editor.onFrame({ ...payload, captureId: 2 }, new Uint8ClampedArray(0));
    editor.adoptSelection({ ...area, captureId: 2 });
    editor.adoptShortcut({ ...copy, captureId: 2, expectedCrop: null });
    expect(api.overlayCopyFrame).not.toHaveBeenCalled();
  });

  it("does not export an expanded crop or a new drawing for an older queued command", async () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    editor.adoptSelection(area);
    key("KeyA", false, "a", { ctrlKey: true });
    expect(editor.getView().selection).toEqual({ x: 0, y: 0, w: 800, h: 600 });
    editor.adoptShortcut(copy);
    expect(api.overlayCopyFrame).not.toHaveBeenCalled();
    editor.onFrame({ ...payload, captureId: 2 }, new Uint8ClampedArray(0));
    editor.adoptSelection({ ...area, captureId: 2 });
    editor.setTool("rect");
    drag([160, 220], [250, 300]);
    editor.closeInput();
    editor.adoptShortcut({ ...copy, captureId: 2 });
    await vi.advanceTimersByTimeAsync(0);
    expect(api.overlayFinish).not.toHaveBeenCalled();
  });

  it("requires the exact physical bounds for a queued copy", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    editor.adoptSelection(area);
    editor.adoptShortcut({ ...copy, expectedCrop: [120, 180, 359, 240] });
    expect(api.overlayCopyFrame).not.toHaveBeenCalled();
  });

  it("cancels a queued copy as soon as the user picks a masking tool on the toolbar", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    editor.adoptSelection(area);
    editor.setTool("blur");
    editor.adoptShortcut(copy);
    expect(api.overlayCopyFrame).not.toHaveBeenCalled();
    expect(editor.getView().tool).toBe("blur");
  });

  it("uses physical pixels and preserves the release corner on a scaled monitor", () => {
    Object.assign(window, { devicePixelRatio: 1.5 });
    editor.onFrame({ ...payload, width: 1200, height: 900 }, new Uint8ClampedArray(0));
    editor.adoptSelection(area);
    expect(editor.getView()).toMatchObject({
      phase: "ready", settled: true, selection: { x: 80, y: 120, w: 240, h: 160 }, corner: { right: false, bottom: false },
    });
    editor.adoptShortcut(copy);
    expect(api.overlayCopyFrame).toHaveBeenCalledWith(expect.objectContaining({ origin: [120, 180], width: 360, height: 240 }));
    editor.adoptShortcut(copy);
    expect(api.overlayCopyFrame).toHaveBeenCalledTimes(1);
  });

  it("discards a stale or invalid selection and never overrides a gesture in the new frame", () => {
    editor.onFrame({ ...payload, captureId: 2 }, new Uint8ClampedArray(0));
    editor.adoptSelection(area);
    editor.adoptSelection({ ...area, captureId: 2, x: -1 });
    editor.adoptSelection({ ...area, captureId: 2, w: 4 });
    editor.adoptSelection({ ...area, captureId: 2, h: 800 });
    expect(editor.getView().selection).toBeNull();
    drag([100, 100], [200, 200]);
    editor.adoptSelection({ ...area, captureId: 2 });
    editor.adoptShortcut(copy);
    expect(editor.getView().selection).toMatchObject({ x: 100, y: 100, w: 100, h: 100 });
    expect(api.overlayCopyFrame).not.toHaveBeenCalled();
  });

  it("keeps normal editing, tool shortcuts and undo after the hand-off", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    editor.adoptSelection(area);
    editor.adoptShortcut({ ...copy, code: "KeyR", ctrlKey: false });
    drag([160, 220], [250, 300]);
    editor.closeInput();
    expect(editor.getView()).toMatchObject({ tool: "rect", canUndo: true });
    key("KeyZ", false, "z", { ctrlKey: true });
    expect(editor.getView()).toMatchObject({ canUndo: false, canRedo: true });
  });

  it("handles Windows Ctrl+C without a physical key code after a native gesture", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    editor.adoptSelection(area);
    key("Unidentified", false, "с", { ctrlKey: true });
    expect(api.overlayCopyFrame).toHaveBeenCalledWith(expect.objectContaining({ origin: [120, 180], width: 360, height: 240 }));
  });
});

describe("Windows copy from the original frame", () => {
  it("uses physical crop coordinates, including a reverse drag on a scaled monitor", async () => {
    Object.assign(window, { devicePixelRatio: 1.5 });
    editor.onFrame({ ...payload, width: 1200, height: 900 }, new Uint8ClampedArray(0));
    drag([300, 240], [80, 60]);
    await editor.finish("copy");
    expect(api.overlayCopyFrame).toHaveBeenCalledWith(
      expect.objectContaining({ captureId: 1, action: "copy", format: "png", origin: [120, 90], width: 330, height: 270, tools: {} }),
    );
    expect(api.overlayFinish).not.toHaveBeenCalled();
  });

  it("always exports the flattened image for a blur even without any numbered marks", async () => {
    vi.stubGlobal("ImageData", class {});
    editor.onFrame(payload, new Uint8ClampedArray(0));
    drag([60, 60], [500, 300]);
    editor.setTool("blur");
    drag([90, 90], [180, 180]);
    expect(editor.getView().markCount).toBe(0);
    await editor.finish("copy");
    expect(api.overlayCopyFrame).not.toHaveBeenCalled();
    expect(api.overlayFinish).toHaveBeenCalledWith(expect.any(Uint8Array), expect.objectContaining({ tools: { blur: 1 } }));
  });

  it("preserves selection for a manual retry if the clipboard is busy", async () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    drag([80, 90], [200, 200]);
    api.overlayCopyFrame.mockRejectedValueOnce("clipboard busy");
    await editor.finish("copy");
    expect(editor.getView()).toMatchObject({ busy: null, phase: "ready", notice: { key: "overlay.notices.copyFailed" } });
    expect(api.overlayFinish).not.toHaveBeenCalled();
    await editor.finish("copy");
    expect(api.overlayCopyFrame).toHaveBeenCalledTimes(2);
  });

  it("does not discard a blur that is still being dragged when Ctrl+C is pressed", async () => {
    vi.stubGlobal("ImageData", class {});
    editor.onFrame(payload, new Uint8ClampedArray(0));
    drag([60, 60], [500, 300]);
    editor.setTool("blur");
    canvas.events.fire("pointerdown", pointer(100, 100));
    canvas.events.fire("pointermove", pointer(230, 160));
    key("KeyC", false, "c", { ctrlKey: true });
    expect(api.overlayCopyFrame).not.toHaveBeenCalled();
    expect(api.overlayFinish).not.toHaveBeenCalled();
    canvas.events.fire("pointerup", pointer(230, 160));
    await editor.finish("copy");
    expect(api.overlayFinish).toHaveBeenCalledWith(expect.any(Uint8Array), expect.objectContaining({ tools: { blur: 1 } }));
  });
});

describe("failed finish", () => {
  it("keeps the snapshot open with the reason and allows a retry", async () => {
    withAnnotation();
    const selection = editor.getView().selection;
    api.overlayFinish.mockRejectedValueOnce("Access is denied. (os error 5)");
    await editor.finish("save");
    const view = editor.getView();
    expect(view.busy).toBeNull();
    expect(view.phase).toBe("ready");
    expect(view.selection).toEqual(selection);
    expect(view.canUndo).toBe(true);
    expect(view.notice).toEqual({ key: "overlay.notices.saveFailed", detail: "Access is denied. (os error 5)", tone: "error" });

    await editor.finish("copy");
    expect(api.overlayFinish).toHaveBeenCalledTimes(2);
  });

  it("names the action that failed", async () => {
    withAnnotation();
    api.overlayFinish.mockRejectedValueOnce(new Error("clipboard busy"));
    await editor.finish("copy");
    expect(editor.getView().notice).toMatchObject({ key: "overlay.notices.copyFailed", detail: "clipboard busy" });
    api.overlayFinish.mockRejectedValueOnce("");
    await editor.finish("addToSet");
    expect(editor.getView().notice).toEqual({ key: "overlay.notices.addFailed", detail: undefined, tone: "error" });
  });

  it("pins with the comments drawn on, the badges as on screen and the corner where it opens", async () => {
    withAnnotation();
    api.overlayFinish.mockRejectedValueOnce("too many pins");
    await editor.finish("pin");
    expect(editor.getView().notice).toMatchObject({ key: "overlay.notices.pinFailed", detail: "too many pins" });
    const meta = (api.overlayFinish.mock.calls[0] as unknown[])[1] as { action: string; letter: string | null; commentsOnImage: boolean; origin: number[] };
    expect(meta).toMatchObject({ action: "pin", letter: null, commentsOnImage: true });
    expect(meta.origin).toHaveLength(2);
  });

  it("stays quiet when the core already reset the overlay", async () => {
    withAnnotation();
    api.overlayFinish.mockImplementationOnce(() => {
      editor.reset();
      return Promise.reject("copy all failed");
    });
    await editor.finish("copyAll");
    expect(editor.getView().notice).toBeNull();
    expect(editor.getView().phase).toBe("empty");
  });
});

describe("callouts outside the selection", () => {
  it("are not created by a click outside the selection", () => {
    withAnnotation();
    editor.setTool("mark");
    drag([50, 50], [50, 50]);
    expect(editor.getView().markCount).toBe(0);
    drag([120, 120], [120, 120]);
    expect(editor.getView().markCount).toBe(1);
  });

  it("are reported when the selection moves away from them", () => {
    withAnnotation();
    editor.setTool("mark");
    drag([120, 120], [120, 120]);
    editor.closeInput();
    editor.setTool("select");
    drag([280, 280], [380, 380]);
    expect(editor.getView().selection).toMatchObject({ x: 200, y: 200 });
    expect(editor.getView().notice).toEqual({ key: "overlay.notices.marksOut", params: { count: 1 }, tone: "info" });
    drag([300, 300], [200, 200]);
    expect(editor.getView().notice).toBeNull();
  });

  it("are left out of the text block sent with the image", async () => {
    withAnnotation();
    editor.setTool("mark");
    drag([120, 120], [120, 120]);
    editor.closeInput();
    drag([280, 280], [280, 280]);
    editor.closeInput();
    editor.setTool("select");
    drag([110, 290], [210, 390]);
    await editor.finish("copy");
    const meta = (api.overlayFinish.mock.calls[0] as unknown[])[1] as { marks: { num: number }[] };
    expect(meta.marks.map((m) => m.num)).toEqual([2]);
  });
});

describe("captions after drawing", () => {
  type Meta = { marks: { num: number; comment: string }[]; commentsOnImage: boolean };
  const meta = (call = 0) => (api.overlayFinish.mock.calls[call] as unknown[])[1] as Meta;
  const lastPrefs = () => {
    const calls = api.updateSettings.mock.calls as unknown[][];
    return (calls[calls.length - 1][0] as { toolPrefs: { captions: unknown } }).toolPrefs;
  };
  const settings = (toolPrefs: Record<string, unknown>) =>
    ({ showHints: true, showLoupe: true, enterAction: "copy", commentPlacement: "onImage", imageFormat: "png", jpgQuality: 90, toolPrefs }) as unknown as Settings;

  function selectArea(): void {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    drag([100, 100], [300, 300]);
  }

  function captionsOn(tool: "arrow" | "rect"): void {
    editor.setTool(tool);
    expect(editor.getView().captions).toBe(true);
  }

  function captionsOff(tool: "arrow" | "rect"): void {
    editor.setTool(tool);
    key("KeyT", false, "T", { shiftKey: true });
    expect(editor.getView().captions).toBe(false);
  }

  it("are on by default", () => {
    selectArea();
    editor.setTool("arrow");
    expect(editor.getView().captions).toBe(true);
    drag([150, 150], [250, 250]);
    expect(editor.getView().input).toMatchObject({ kind: "mark", caption: true, stoppable: true, label: "1" });
    editor.closeInput();
    editor.setTool("select");
    expect(editor.getView().captions).toBeNull();
  });

  it("turn off with Shift+T for the active shape tool and are saved with the tool prefs", () => {
    selectArea();
    key("KeyT", false, "T", { shiftKey: true });
    expect(editor.getView().captions).toBeNull();
    vi.advanceTimersByTime(600);
    expect(api.updateSettings).not.toHaveBeenCalled();

    captionsOff("rect");
    editor.setTool("arrow");
    expect(editor.getView().captions).toBe(true);
    vi.advanceTimersByTime(499);
    expect(api.updateSettings).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(api.updateSettings).toHaveBeenCalledTimes(1);
    expect(lastPrefs().captions).toEqual({ arrow: true, rect: false });
    editor.setTool("rect");
    key("KeyT", false, "T", { shiftKey: true });
    expect(editor.getView().captions).toBe(true);
    drag([150, 150], [250, 250]);
    expect(editor.getView().input).toMatchObject({ caption: true });
  });

  it("leave the shape plain when turned off", () => {
    selectArea();
    captionsOff("arrow");
    drag([150, 150], [250, 250]);
    expect(editor.getView()).toMatchObject({ input: null, markCount: 0, canUndo: true });
  });

  it("let the press that closes a caption start the next shape, even where its bubble then appears", () => {
    selectArea();
    captionsOn("arrow");
    drag([150, 150], [250, 250]);
    editor.setInputValue("first");
    // The bubble of "first" goes below its badge, across (150, 185), once the input closes.
    drag([150, 185], [260, 185]);
    expect(editor.getView().input).toMatchObject({ caption: true, label: "2" });
  });

  it("put the shape and its text in one undo step and send the text as a mark", async () => {
    selectArea();
    captionsOn("arrow");
    drag([150, 150], [250, 250]);
    expect(editor.getView().input).toMatchObject({ kind: "mark", caption: true, stoppable: true, label: "1", value: "" });
    // Not a callout for the toolbar until it has text: the placement switch does not blink with every shape.
    expect(editor.getView().markCount).toBe(0);
    editor.setInputValue(" ");
    expect(editor.getView().markCount).toBe(0);
    editor.setInputValue("  Кнопка   не реагирует ");
    expect(editor.getView().markCount).toBe(1);
    editor.submitInput();
    expect(editor.getView()).toMatchObject({ input: null, markCount: 1, tool: "arrow" });
    editor.undo();
    expect(editor.getView()).toMatchObject({ canUndo: false, markCount: 0 });
    editor.redo();
    expect(editor.getView().markCount).toBe(1);
    await editor.finish("copy");
    expect(meta().marks).toEqual([{ num: 1, comment: "Кнопка не реагирует" }]);
    expect(meta().commentsOnImage).toBe(true);
  });

  it("leave the plain shape in the same step when the text stays empty", () => {
    selectArea();
    captionsOn("rect");
    drag([150, 150], [250, 250]);
    expect(editor.getView().input).toMatchObject({ caption: true, label: "1" });
    editor.closeInput();
    expect(editor.getView()).toMatchObject({ input: null, markCount: 0, canUndo: true });
    editor.undo();
    expect(editor.getView().canUndo).toBe(false);
    editor.redo();
    expect(editor.getView().markCount).toBe(0);
  });

  it("let a press while the input is open start the next shape", async () => {
    selectArea();
    captionsOn("arrow");
    drag([150, 150], [250, 250]);
    const first = editor.getView().input!.id;
    editor.setInputValue("first");
    drag([150, 200], [250, 280]);
    const view = editor.getView();
    expect(view.input).toMatchObject({ label: "2", value: "" });
    expect(view.input!.id).not.toBe(first);
    expect(view.markCount).toBe(1);
    // A late blur of the first input does not close the second one.
    editor.closeInput(first);
    expect(editor.getView().input).toMatchObject({ label: "2" });
    editor.setInputValue("second");
    expect(editor.getView().markCount).toBe(2);
    await editor.finish("copy");
    expect(meta().marks).toEqual([
      { num: 1, comment: "first" },
      { num: 2, comment: "second" },
    ]);
  });

  it("only commit on a press when the input was not opened by drawing", () => {
    selectArea();
    captionsOff("arrow");
    drag([150, 150], [250, 250]);
    dblclick(200, 200);
    expect(editor.getView().input).toMatchObject({ caption: true, stoppable: false, label: "1" });
    drag([150, 280], [250, 290]);
    expect(editor.getView()).toMatchObject({ input: null, markCount: 0 });
    // The press drew nothing: the arrow is the only step.
    editor.undo();
    expect(editor.getView().canUndo).toBe(false);
  });

  it("leave a shape shorter than the badge plain", () => {
    selectArea();
    captionsOn("arrow");
    drag([150, 150], [170, 160]);
    expect(editor.getView()).toMatchObject({ input: null, markCount: 0, canUndo: true, notice: null });
    captionsOn("rect");
    drag([150, 150], [175, 160]);
    expect(editor.getView()).toMatchObject({ input: null, markCount: 0 });
    drag([150, 150], [180, 160]);
    expect(editor.getView().input).not.toBeNull();
  });

  it("are not added to a shape that starts outside the selection", () => {
    withAnnotation();
    captionsOn("arrow");
    drag([50, 50], [200, 200]);
    expect(editor.getView()).toMatchObject({ input: null, markCount: 0 });
    expect(editor.getView().notice).toEqual({ key: "overlay.notices.captionOutside", tone: "info" });
    // Only the tip outside: the caption stays.
    drag([200, 200], [400, 400]);
    expect(editor.getView().input).toMatchObject({ label: "1" });
  });

  it("are not added past 99 callouts", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    drag([0, 0], [800, 600]);
    editor.setTool("mark");
    for (let i = 0; i < 99; i++) {
      const p: [number, number] = [20 + (i % 19) * 40, 20 + Math.floor(i / 19) * 40];
      drag(p, p);
      editor.closeInput();
    }
    expect(editor.getView().markCount).toBe(99);
    captionsOn("arrow");
    drag([20, 400], [300, 400]);
    expect(editor.getView()).toMatchObject({ input: null, markCount: 99 });
    expect(editor.getView().notice).toMatchObject({ key: "overlay.notices.marksLimit", params: { count: 99 } });
  });

  it("are added on double-click and leave no trace when they stay empty", () => {
    withAnnotation();
    editor.setTool("select");
    dblclick(150, 200);
    expect(editor.getView().input).toMatchObject({ caption: true, stoppable: false, label: "1" });
    editor.closeInput();
    expect(editor.getView()).toMatchObject({ markCount: 0, canRedo: false });
    editor.undo();
    expect(editor.getView().canUndo).toBe(false);
    editor.redo();

    dblclick(150, 200);
    editor.setInputValue("frame");
    editor.closeInput();
    expect(editor.getView().markCount).toBe(1);
    editor.undo();
    expect(editor.getView()).toMatchObject({ markCount: 0, canUndo: true });
  });

  it("share the numbering with marks and keep their number when a mark goes", async () => {
    selectArea();
    editor.setTool("mark");
    drag([120, 120], [120, 120]);
    editor.setInputValue("mark");
    editor.closeInput();
    captionsOn("rect");
    drag([150, 150], [250, 250]);
    expect(editor.getView().input).toMatchObject({ label: "2" });
    editor.setInputValue("frame");
    editor.closeInput();
    editor.setTool("select");
    drag([120, 120], [120, 120]);
    key("Delete");
    expect(editor.getView().markCount).toBe(1);
    await editor.finish("copy");
    expect(meta().marks).toEqual([{ num: 2, comment: "frame" }]);
  });

  it("go into the separate text like the other callouts", async () => {
    selectArea();
    captionsOn("arrow");
    drag([150, 150], [250, 250]);
    editor.setInputValue("text");
    editor.submitInput();
    editor.setCommentPlacement("separate");
    await editor.finish("copy");
    expect(meta()).toMatchObject({ commentsOnImage: false, marks: [{ num: 1, comment: "text" }] });
  });

  it("open on Enter for a selected captioned shape; Enter on a plain shape finishes", () => {
    withAnnotation();
    captionsOn("arrow");
    drag([120, 200], [280, 200]);
    editor.setInputValue("arrow");
    editor.submitInput();
    editor.setTool("select");
    drag([200, 200], [200, 200]);
    key("Enter");
    expect(editor.getView().input).toMatchObject({ caption: true, stoppable: false, value: "arrow" });
    editor.closeInput();
    drag([150, 180], [150, 180]);
    key("Enter");
    expect(editor.getView().busy).toBe("copy");
  });

  it("stop after drawing from the input, keeping its text", async () => {
    selectArea();
    captionsOn("arrow");
    drag([150, 150], [250, 250]);
    editor.setInputValue("kept");
    // Shift+T typed in the input is text, not the switch.
    key("KeyT", false, "T", { shiftKey: true, target: new FakeInput() });
    expect(editor.getView().captions).toBe(true);
    editor.stopCaptions();
    expect(editor.getView()).toMatchObject({ input: null, captions: false, markCount: 1 });
    vi.advanceTimersByTime(500);
    expect(lastPrefs().captions).toEqual({ arrow: false, rect: true });
    drag([150, 200], [250, 280]);
    expect(editor.getView()).toMatchObject({ input: null, markCount: 1 });
    await editor.finish("copy");
    expect(meta().marks).toEqual([{ num: 1, comment: "kept" }]);
  });

  it("are not reverted by a settings event while the switch is being saved", async () => {
    selectArea();
    captionsOff("arrow");
    editor.applySettings(settings({}));
    expect(editor.getView().captions).toBe(false);
    vi.advanceTimersByTime(500);
    expect(api.updateSettings).toHaveBeenCalledTimes(1);
    // Sent but not confirmed yet: an event from before the save still carries the old switch.
    editor.applySettings(settings({}));
    expect(editor.getView().captions).toBe(false);
    for (let i = 0; i < 5; i++) await Promise.resolve();
    editor.applySettings(settings({ captions: { arrow: true, rect: false } }));
    expect(editor.getView().captions).toBe(true);
  });
});

describe("double-click on a shape", () => {
  it("adds a caption with the Callout tool, without the mark its first click placed", async () => {
    withAnnotation();
    editor.setTool("mark");
    dblclick(150, 200);
    expect(editor.getView().input).toMatchObject({ caption: true, stoppable: false, label: "1" });
    editor.setInputValue("frame");
    editor.closeInput();
    expect(editor.getView().markCount).toBe(1);
    await editor.finish("copy");
    expect(((api.overlayFinish.mock.calls[0] as unknown[])[1] as { marks: unknown[] }).marks).toEqual([{ num: 1, comment: "frame" }]);
  });

  it("leaves no trace of the stray mark in the history", () => {
    withAnnotation();
    editor.setTool("mark");
    dblclick(150, 200);
    editor.setInputValue("frame");
    editor.closeInput();
    editor.undo();
    expect(editor.getView()).toMatchObject({ markCount: 0, canUndo: true });
    editor.undo();
    expect(editor.getView().canUndo).toBe(false);
  });

  it("still places and opens a mark with the Callout tool where there is no shape", () => {
    withAnnotation();
    editor.setTool("mark");
    dblclick(200, 200);
    expect(editor.getView()).toMatchObject({ markCount: 1, input: { caption: false, label: "1" } });
  });

  it("adds a caption with the Select tool and no extra step for the clicks", () => {
    withAnnotation();
    editor.setTool("select");
    dblclick(150, 200);
    expect(editor.getView().input).toMatchObject({ caption: true, label: "1" });
    editor.closeInput();
    editor.undo();
    expect(editor.getView().canUndo).toBe(false);
  });

  it("takes back a tiny shape drawn by a shaky first click", () => {
    withAnnotation();
    editor.setTool("arrow");
    dblclick(150, 200, 4);
    expect(editor.getView().input).toMatchObject({ caption: true, label: "1" });
    editor.setInputValue("frame");
    editor.closeInput();
    editor.undo();
    expect(editor.getView()).toMatchObject({ markCount: 0, canUndo: true });
    editor.undo();
    expect(editor.getView().canUndo).toBe(false);
  });

  it("keeps a shape drawn before the double-click", () => {
    withAnnotation();
    editor.setTool("arrow");
    drag([170, 200], [174, 200]);
    dblclick(170, 200);
    // The tiny arrow was meant: it is on top and gets the caption, the rectangle stays plain.
    editor.setInputValue("arrow");
    editor.closeInput();
    editor.undo();
    editor.undo();
    expect(editor.getView().canUndo).toBe(true);
  });

  it("does not open marks or text with the shape tools", () => {
    withAnnotation();
    editor.setTool("mark");
    click(200, 200);
    editor.closeInput();
    editor.setTool("arrow");
    dblclick(200, 200);
    expect(editor.getView().input).toBeNull();
    editor.setTool("select");
    dblclick(200, 200);
    expect(editor.getView().input).toMatchObject({ caption: false, label: "1" });
  });
});

describe("annotation handles", () => {
  it("add no undo step for a click without a drag", () => {
    withAnnotation();
    editor.setTool("select");
    drag([150, 200], [150, 200]);
    drag([250, 250], [250, 250]);
    drag([250, 250], [251, 251]);
    editor.undo();
    expect(editor.getView().canUndo).toBe(false);
    editor.redo();
    drag([150, 200], [150, 200]);
    drag([250, 250], [270, 270]);
    editor.undo();
    expect(editor.getView().canUndo).toBe(true);
  });

  /** Selection 100..300 and a selected arrow from (150, 150) to (250, 250) with caption 1. */
  function selectedCaptionedArrow(): void {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    drag([100, 100], [300, 300]);
    editor.setTool("arrow");
    drag([150, 150], [250, 250]);
    editor.setInputValue("start");
    editor.submitInput();
    editor.setTool("select");
    click(200, 200);
  }

  it("make the whole caption badge of a selected arrow its start handle", () => {
    selectedCaptionedArrow();
    // On the badge ring, off the small square around the start point.
    canvas.events.fire("pointermove", pointer(137, 150));
    expect(canvas.style.cursor).toBe("pointer");
    canvas.events.fire("pointermove", pointer(200, 200));
    expect(canvas.style.cursor).toBe("move");
  });

  it("report a caption whose start was dragged out of the selection", () => {
    selectedCaptionedArrow();
    drag([150, 150], [50, 50]);
    expect(editor.getView().notice).toEqual({ key: "overlay.notices.marksOut", params: { count: 1 }, tone: "info" });
  });
});

describe("Lightshot habits", () => {
  const ctrl = (code: string, repeat = false) => key(code, repeat, code, { ctrlKey: true });
  const finishMetaOf = (call = 0) => (api.overlayFinish.mock.calls[call] as unknown[])[1] as { action: string; hint?: string };

  it("copies on Ctrl+D with a ready selection and tells the core there is no upload", async () => {
    withAnnotation();
    ctrl("KeyD");
    expect(editor.getView().busy).toBe("copy");
    await vi.waitFor(() => expect(api.overlayFinish).toHaveBeenCalledTimes(1));
    expect(finishMetaOf()).toMatchObject({ action: "copy", hint: "noUpload" });
  });

  it("does not send the hint with a plain Ctrl+C", async () => {
    withAnnotation();
    ctrl("KeyC");
    await vi.waitFor(() => expect(api.overlayFinish).toHaveBeenCalledTimes(1));
    expect(finishMetaOf().hint).toBeUndefined();
  });

  it("explains on Ctrl+D before anything is selected", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    ctrl("KeyD");
    expect(api.overlayFinish).not.toHaveBeenCalled();
    expect(editor.getView().notice).toEqual({
      key: "overlay.notices.noUpload",
      params: { copy: "Ctrl+C", paste: "Ctrl+V" },
      tone: "info",
    });
  });

  it("points to the editing keys on Ctrl+E", () => {
    withAnnotation();
    ctrl("KeyE");
    expect(editor.getView().notice).toEqual({ key: "overlay.notices.editHere", tone: "info" });
    expect(editor.getView().phase).toBe("ready");
    expect(api.overlayFinish).not.toHaveBeenCalled();
  });

  it("shows the same notice on Ctrl+E before anything is selected", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    ctrl("KeyE");
    expect(editor.getView().notice).toEqual({ key: "overlay.notices.editHere", tone: "info" });
    expect(editor.getView().phase).toBe("idle");
    expect(api.overlayFinish).not.toHaveBeenCalled();
    expect(api.overlayCancel).not.toHaveBeenCalled();
  });

  it("closes on Ctrl+X with the same layers and second press as Esc", () => {
    withAnnotation();
    ctrl("KeyX");
    expect(editor.getView().tool).toBe("select");
    ctrl("KeyX");
    expect(editor.getView().armed).toBe(true);
    expect(api.overlayCancel).not.toHaveBeenCalled();
    ctrl("KeyX", true);
    expect(api.overlayCancel).not.toHaveBeenCalled();
    ctrl("KeyX");
    expect(api.overlayCancel).toHaveBeenCalledTimes(1);
  });

  it("closes an empty overlay on Ctrl+X at once", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    ctrl("KeyX");
    expect(api.overlayCancel).toHaveBeenCalledTimes(1);
  });

  it("ignores a held Ctrl+D and any habit while finishing", async () => {
    withAnnotation();
    ctrl("KeyD", true);
    expect(editor.getView().busy).toBeNull();
    ctrl("KeyS");
    expect(editor.getView().busy).toBe("save");
    ctrl("KeyX");
    ctrl("KeyD");
    expect(api.overlayCancel).not.toHaveBeenCalled();
    await vi.waitFor(() => expect(api.overlayFinish).toHaveBeenCalledTimes(1));
    expect(finishMetaOf()).toMatchObject({ action: "save" });
  });
});

describe("loupe", () => {
  const settings = (showLoupe: boolean) =>
    ({ showHints: true, showLoupe, enterAction: "copy", commentPlacement: "onImage", imageFormat: "png", jpgQuality: 90, toolPrefs: {} }) as unknown as Settings;

  /** Before the selection is done, nothing but the loupe redraws on a plain pointer move. */
  function hoverRedraws(x: number, y: number): boolean {
    flushFrames();
    canvas.events.fire("pointermove", pointer(x, y));
    const redraws = frames.length > 0;
    flushFrames();
    return redraws;
  }

  it("follows the pointer while the area is chosen, not after", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    expect(hoverRedraws(50, 50)).toBe(true);
    drag([100, 100], [300, 300]);
    expect(hoverRedraws(150, 150)).toBe(false);
  });

  it("stays hidden while the switch in Settings is off", () => {
    editor.applySettings(settings(false));
    editor.onFrame(payload, new Uint8ClampedArray(0));
    expect(hoverRedraws(50, 50)).toBe(false);
    editor.applySettings(settings(true));
    expect(hoverRedraws(60, 60)).toBe(true);
  });

  it("turns off with Z and saves the setting; a settings event sent before the save does not undo it", async () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    key("KeyZ", false, "z");
    expect(api.updateSettings).toHaveBeenCalledWith({ showLoupe: false });
    expect(hoverRedraws(50, 50)).toBe(false);
    editor.applySettings(settings(true));
    expect(hoverRedraws(60, 60)).toBe(false);
    for (let i = 0; i < 5; i++) await Promise.resolve();
    // Saved: settings events apply again, such as the switch turned back on in Settings.
    editor.applySettings(settings(true));
    expect(hoverRedraws(70, 70)).toBe(true);
    key("KeyZ", false, "z");
    expect(api.updateSettings).toHaveBeenLastCalledWith({ showLoupe: false });
    expect(hoverRedraws(80, 80)).toBe(false);
    for (let i = 0; i < 5; i++) await Promise.resolve();
    editor.applySettings(settings(false));
    key("KeyZ", false, "z");
    expect(api.updateSettings).toHaveBeenLastCalledWith({ showLoupe: true });
    expect(hoverRedraws(90, 90)).toBe(true);
  });

  it("does not switch with Z once the area is selected, where it is not shown", () => {
    editor.onFrame(payload, new Uint8ClampedArray(0));
    drag([100, 100], [300, 300]);
    key("KeyZ", false, "z");
    expect(api.updateSettings).not.toHaveBeenCalled();
    editor.reset();
    editor.onFrame(payload, new Uint8ClampedArray(0));
    expect(hoverRedraws(50, 50)).toBe(true);
  });
});
