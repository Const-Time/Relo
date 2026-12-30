import type { RemoteDisplayModesView } from "../types/remote";
import type { SavedDisplayResolutionPolicy } from "./displayResolutionPolicy";
import { computeStageViewportMetrics } from "./stageViewportEngine.ts";
import {
  applyRetinaMode, createResizeQueue, isWindowsVirtualScreen, largerThan4k,
  planRetinaMode, retinaDefault, retinaScale, shouldUseRetinaText,
  retinaPixelPercent, retinaFrameMatches,
  type RetinaMode, type RetinaDisplayDriver,
} from "./windowsRetina.ts";

const { describe, it }: {
  describe(name: string, fn: () => void): void;
  it(name: string, fn: () => void | Promise<void>): void;
} = await import("node:test" as string);
const assert: {
  equal(actual: unknown, expected: unknown): void;
  deepEqual(actual: unknown, expected: unknown): void;
  ok(value: unknown): asserts value;
} = (await import("node:assert/strict" as string)).default;

const screen = { width: 2560, height: 1440, dpr: 2 };
const native = { width: 5120, height: 2880, scale: 200 };
const compatible = { width: 3840, height: 2160, scale: 150 };
const policy: SavedDisplayResolutionPolicy = {
  scope: "on_connect", kind: "fixed", width: 3840, height: 2160,
  hiDpi: true, updatedAtMs: 1,
};

describe("Windows virtual desktop Retina policy", () => {
  it("distinguishes actual 5K reception from 4096 encoding and the 4K fallback", () => {
    const view = { ...screen, height: 1288 };
    const mode = planRetinaMode(view);
    const key = "host::display-0";
    const received = (w: number, h: number, sessionKey = key) => ({ w, h, sessionKey });
    assert.ok(mode);
    assert.deepEqual(mode, { width: 5120, height: 2576, scale: 200 });
    assert.deepEqual(planRetinaMode(view, null, true), { width: 3840, height: 1932, scale: 150 });
    for (const [width, height, percent] of [
      [5120, 2576, 100], [4096, 2060, 80], [3840, 1932, 75],
    ]) {
      const frame = received(width, height);
      assert.equal(retinaPixelPercent(view, frame, key), percent);
      assert.equal(retinaFrameMatches(mode, frame, key), percent === 100);
    }
    for (const frame of [received(5120, 2576, ""), received(5120, 2576, "host::display-1"),
      received(0, 0), received(0, Number.NaN)]) {
      assert.equal(retinaPixelPercent(view, frame, key), null);
      assert.equal(retinaFrameMatches(mode, frame, key), false);
    }
    assert.equal(retinaPixelPercent(screen, received(5120, 2880), key), 100);
  });

  it("excludes the QEMU console, other platforms and multi-monitor composites", () => {
    const screen = (id: string, managed: boolean, node_kind = "windows_desktop") =>
      isWindowsVirtualScreen({ id, capabilities: { node_kind, desktop: { is_virtual: managed } } });
    assert.equal(screen("display-0", true), true);
    assert.equal(screen("display-1", false), false);
    assert.equal(screen("display-0", true, "mac_os_desktop"), false);
    assert.equal(screen("desktop-all", true), false);
    assert.equal(screen("display-2-stale", true), false);
  });

  it("upgrades equivalent 4K/150% and existing window-fit workspaces only", () => {
    assert.equal(retinaDefault(screen, null, null), true);
    assert.equal(retinaDefault(screen, policy, 150), true);
    assert.equal(retinaDefault(screen, { ...policy, kind: "fit_window" }, null), true);
    assert.equal(retinaDefault(screen, policy, 125), false);
    assert.equal(retinaDefault(screen, policy, null), false);
    assert.equal(retinaDefault(screen, { ...policy, scope: "permanent" }, 150), false);
    assert.equal(retinaDefault(screen, { ...policy, kind: "match_mobile" }, 150), false);
    assert.equal(retinaDefault({ ...screen, dpr: 1 }, null, null), false);
  });

  it("matches real backing pixels, toolbar changes, fullscreen and 1x screens", () => {
    assert.deepEqual(planRetinaMode(screen), native);
    assert.deepEqual(planRetinaMode({ ...screen, height: 1397 }),
      { width: 5120, height: 2794, scale: 200 });
    assert.deepEqual(planRetinaMode({ width: 1501, height: 925, dpr: 2 }),
      { width: 3002, height: 1850, scale: 200 });
    assert.deepEqual(planRetinaMode({ ...screen, dpr: 1 }),
      { width: 2560, height: 1440, scale: 100 });
    assert.equal(planRetinaMode({ ...screen, width: 0 }), null);
    assert.equal(planRetinaMode({ ...screen, height: 1 }), null);
    assert.equal(planRetinaMode({ ...screen, dpr: NaN }), null);
  });

  it("bounds sizes to encoder, MttVDD and WebKit limits in both orientations", () => {
    const wide = { ...screen, height: 966 };
    assert.deepEqual(planRetinaMode(wide), { width: 5120, height: 1932, scale: 200 });
    assert.equal(planRetinaMode(wide, 2160)?.width, 3840);
    assert.equal(planRetinaMode(wide, 1080)?.width, 1920);
    assert.equal(planRetinaMode({ width: 966, height: 2560, dpr: 2 }, 2160)?.height, 3840);
    assert.deepEqual(planRetinaMode(screen, null, true), compatible);
    assert.deepEqual(planRetinaMode(screen, 2160), compatible);
    assert.deepEqual(planRetinaMode(screen, 1080),
      { width: 1920, height: 1080, scale: 100 });
    assert.deepEqual(planRetinaMode({ width: 1440, height: 2560, dpr: 2 }),
      { width: 2430, height: 4320, scale: 175 });
    for (const w of [320, 801, 1255, 1728, 1920, 2560, 3840]) {
      for (const h of [240, 800, 915, 1080, 1440, 2016, 3000]) {
        for (const dpr of [1, 1.25, 1.5, 2, 3]) {
          for (const fallback of [false, true]) {
            const m = planRetinaMode({ width: w, height: h, dpr }, null, fallback);
            assert.ok(m && m.width >= 800 && m.height >= 600);
            assert.ok(m.width <= 5120 && m.height <= 4320 && Math.min(m.width, m.height) <= 2880);
            assert.equal((m.width | m.height) & 1, 0);
            assert.ok(!fallback || !largerThan4k(m.width, m.height));
          }
        }
      }
    }
    assert.equal(retinaScale(screen, 5120, 2880, [100, 125, 150]), 150);
    assert.equal(retinaScale(screen, 3840, 2160, [0, 100, 175, 300]), 175);
  });

  it("does not resample an entire display for one unused backing pixel", () => {
    const args = {
      displayWidth: 1280.5, displayHeight: 720.5, frameWidth: 2560, frameHeight: 1440, dpr: 2,
      state: { scaleMode: "adaptive" as const, customPhysicalScale: 1, panOffset: { x: 0, y: 0 } },
    };
    const m = computeStageViewportMetrics({ ...args, fitWindowResolution: true });
    assert.equal(m.logicalScale, 0.5);
    assert.equal(m.effectivePhysicalScale, 1);
    assert.equal(m.renderedCssWidth, 1280);
    assert.ok(computeStageViewportMetrics(args).logicalScale > 0.5);
    assert.ok(computeStageViewportMetrics({ ...args, displayHeight: 600, fitWindowResolution: true })
      .logicalScale < 0.5);
  });

  it("uses automatic full chroma only on matching, supported high-quality LAN sessions", () => {
    const options: Parameters<typeof shouldUseRetinaText>[0] = {
      activeKey: "host::display-0", appliedKey: "host::display-0", directLan: true,
      hardwareH264: true, supports444: true, hybrid: false, dataSaver: false,
      optedOut: false, codec: "auto", preset: "original", bitrateMbps: 50,
    };
    assert.equal(shouldUseRetinaText(options), true);
    const high = { ...options, nativeKey: options.activeKey, manual: true };
    assert.equal(shouldUseRetinaText(high), false);
    assert.equal(shouldUseRetinaText({ ...high, manual: false }), false);
    assert.equal(shouldUseRetinaText({ ...high, nativeKey: "", appliedKey: "" }), true);
    assert.equal(shouldUseRetinaText({ ...high, activeKey: "other::display-0" }), true);
    assert.equal(shouldUseRetinaText({ ...high, activeKey: "host::display-1" }), true);
    assert.equal(shouldUseRetinaText({ ...options, preset: "auto", bitrateMbps: null }), true);
    const disallowed: Partial<typeof options>[] = [
      { activeKey: "host::display-1" }, { appliedKey: "" }, { directLan: false },
      { hardwareH264: false }, { supports444: false }, { hybrid: true }, { dataSaver: true },
      { optedOut: true }, { codec: "hevc" }, { preset: "balanced" }, { bitrateMbps: 10 },
    ];
    for (const patch of disallowed) assert.equal(shouldUseRetinaText({ ...options, ...patch }), false);
  });
});

function fakeDriver(
  initial: RetinaMode,
  apply: (m: RetinaMode) => RetinaMode,
  steps = [100, 125, 150, 175, 200],
) {
  let current = initial;
  const writes: RetinaMode[] = [];
  const driver: RetinaDisplayDriver = {
    async read(): Promise<RemoteDisplayModesView> {
      return {
        target_id: "display-0", original: [initial.width, initial.height], modes: [],
        current: [current.width, current.height], current_scale_percent: current.scale,
        scale_options: steps,
      };
    },
    async write(m) { writes.push(m); current = apply(m); },
  };
  return { driver, writes };
}

describe("Retina display mode changes", () => {
  it("does not reapply an already matching mode", async () => {
    const { driver, writes } = fakeDriver(native, (m) => m);
    const before: RetinaMode[] = [];
    const result = await applyRetinaMode(driver, screen, native, () => true, (m) => before.push(m));
    assert.deepEqual(result, native);
    assert.deepEqual(writes, []);
    assert.deepEqual(before, [native]);
  });

  it("reads back the selected mode and corrects DPI once after a Windows mode substitution", async () => {
    const { driver, writes } = fakeDriver(compatible, (m) => ({ ...compatible, scale: m.scale }));
    const result = await applyRetinaMode(driver, screen, native, () => true, () => {});
    assert.deepEqual(result, compatible);
    assert.deepEqual(writes, [native, compatible]);
  });

  it("preserves usable workspace when 5K applies but scaling stays locked at 150%", async () => {
    for (const steps of [[100, 125, 150], [100, 125, 150, 175, 200], []]) {
      const { driver, writes } = fakeDriver(compatible, (m) => ({ ...m, scale: 150 }), steps);
      const result = await applyRetinaMode(driver, screen, native, () => true, () => {});
      assert.deepEqual(result, compatible);
      assert.deepEqual(writes, [native, compatible]);
    }
  });

  it("does not write a stale correction after the screen or session changes", async () => {
    const { driver, writes } = fakeDriver(compatible, () => ({ ...compatible, scale: 200 }));
    const result = await applyRetinaMode(driver, screen, native, () => writes.length === 0, () => {});
    assert.equal(result, null);
    assert.deepEqual(writes, [native]);
  });

  it("keeps just the latest settled resize, including a return to the original size", async () => {
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const starts: number[] = [], ends: number[] = [];
    const q = createResizeQueue<number>(async (size, current) => {
      starts.push(size);
      await gate;
      if (current()) ends.push(size);
    }, () => assert.ok(false));
    const work = q.schedule(5120);
    for (let i = 0; i < 50; i++) void q.schedule(4000 + i);
    void q.schedule(3840);
    assert.deepEqual(starts, [5120]);
    release();
    await work;
    assert.deepEqual(starts, [5120, 3840]);
    assert.deepEqual(ends, [3840]);
  });

  it("discards a pending write and a stale RPC failure after unmount", async () => {
    const events: string[] = [];
    const q = createResizeQueue<string>(async (name) => {
      events.push(name);
      throw new Error("disconnected");
    }, () => events.push("error"));
    const work = q.schedule("initial");
    void q.schedule("queued");
    q.cancel();
    await work;
    assert.deepEqual(events, ["initial"]);
    await q.schedule("new");
    assert.deepEqual(events, ["initial", "new", "error"]);
  });
});
