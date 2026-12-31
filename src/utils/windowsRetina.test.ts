import type { RemoteDisplayModesView } from "../types/remote";
import type { SavedDisplayResolutionPolicy } from "./displayResolutionPolicy";
import { computeStageViewportMetrics } from "./stageViewportEngine.ts";
import {
  applyRetinaMode, createResizeQueue, largerThan4k, physicalRetinaMode,
  planRetinaMode, retinaDefault, retinaScale, shouldUseRetinaText,
  retinaPixelPercent, retinaFrameMatches, retinaDisplayForController, retinaTargetKey,
  restoreRetinaMode, windowsDriver, windowsScreenKind,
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
  rejects(promise: Promise<unknown>, pattern: RegExp): Promise<void>;
} = (await import("node:assert/strict" as string)).default;

const screen = { width: 2560, height: 1440, dpr: 2 };
const native = { width: 5120, height: 2880, scale: 200 };
const compatible = { width: 3840, height: 2160, scale: 150 };
const policy: SavedDisplayResolutionPolicy = {
  scope: "on_connect", kind: "fixed", width: 3840, height: 2160,
  hiDpi: true, updatedAtMs: 1,
};

const physical = { maxShortEdge: null, compatibility: false };
const monitor: RemoteDisplayModesView = {
  target_id: "display-0",
  current: [1920, 1080], original: [1920, 1080], current_scale_percent: 100,
  scale_options: [100, 125, 150, 175, 200], supports_hi_dpi: true,
  modes: [[1280, 720], [1600, 900], [1920, 1080], [2560, 1440], [3840, 2160]]
    .map(([width, height]) => ({ width, height })),
};

describe("Windows monitor fit on desktop controllers", () => {
  const controller = { platform: "windows", mobile: false, web: false, fitTarget: "physical" } as const;
  const target = (is_virtual: boolean) => ({
    id: "display-0", capabilities: { node_kind: "windows_desktop", desktop: { is_virtual } },
  });
  it("supports Mac and Windows desktop controllers without requiring a virtual display", () => {
    for (const platform of ["windows", "Win32", "Win64", "macos", "MacIntel"]) {
      const local = { ...controller, platform };
      assert.equal(retinaDisplayForController(target(false), local), "physical");
      assert.equal(retinaDisplayForController(target(true), local), "virtual");
      assert.equal(retinaDisplayForController(target(false), { ...local, web: true }), null);
      assert.equal(retinaDisplayForController(target(true), { ...local, mobile: true }), null);
    }
    for (const platform of ["linux", "ios", "android", "web"]) {
      assert.equal(retinaDisplayForController(target(false), { ...controller, platform }), null);
    }
  });

  it("respects virtual-only settings and isolates a reused display index", () => {
    const local = { ...controller, fitTarget: "virtual_experimental" } as const;
    assert.equal(retinaDisplayForController(target(false), local), null);
    assert.equal(retinaDisplayForController(target(true), local), "virtual");
    const id = "pc::display-0";
    assert.equal(retinaTargetKey(id, "virtual"), id);
    assert.ok(retinaTargetKey(id, "physical") !== retinaTargetKey(id, "virtual"));
  });

  it("uses Windows fractional scaling and keeps DPI proportional on a 4K physical monitor", () => {
    for (const dpr of [1, 1.25, 1.5, 1.75, 2]) {
      const view = { width: 1920 / dpr, height: 1080 / dpr, dpr };
      const planned = planRetinaMode(view)!;
      assert.deepEqual(physicalRetinaMode(view, monitor, planned, physical),
        { width: 1920, height: 1080, scale: dpr * 100 });
      assert.equal(retinaDefault(view, null, null), dpr > 1);
    }
    assert.deepEqual(physicalRetinaMode(screen, monitor, native, physical), compatible);
    const fiveK = { ...monitor, modes: [...monitor.modes, native] };
    assert.deepEqual(physicalRetinaMode(screen, fiveK, native, physical), native);
    assert.deepEqual(physicalRetinaMode(screen, fiveK, native, { ...physical, compatibility: true }), compatible);
    assert.deepEqual(physicalRetinaMode(screen, fiveK, native, { ...physical, maxShortEdge: 1080 }),
      { width: 1920, height: 1080, scale: 100 });
  });

  it("fits real modes across toolbar changes without rotating the host or inventing a timing", () => {
    const view = { width: 1536, height: 808, dpr: 1.25 };
    assert.deepEqual(physicalRetinaMode(view, monitor, planRetinaMode(view)!, physical),
      { width: 1920, height: 1080, scale: 125 });
    const portrait = { width: 1080, height: 1920 };
    const tall = { width: 720, height: 1280, dpr: 1.5 };
    const rotated: RemoteDisplayModesView = {
      ...monitor, current: [1080, 1920], original: [1080, 1920],
      modes: [...monitor.modes, portrait, { width: 0, height: 1 }],
    };
    assert.deepEqual(physicalRetinaMode(tall, rotated, planRetinaMode(tall)!, physical),
      { ...portrait, scale: 150 });
    // Fitting the upright output into 1440 logical pixels gives 1920/1440,
    // nearest to the 125% Windows step.
    assert.deepEqual(physicalRetinaMode(screen, rotated, native, physical), { ...portrait, scale: 125 });
    for (const dpr of [1, 1.25, 1.5, 2]) {
      for (let width = 560; width <= 3100; width += 79) {
        const viewport = { width, height: Math.round(width * 0.65), dpr };
        const m = physicalRetinaMode(viewport, monitor, planRetinaMode(viewport)!, physical);
        assert.ok(monitor.modes.some((mode) => mode.width === m.width && mode.height === m.height));
        assert.ok(m.scale && monitor.scale_options?.includes(m.scale));
      }
    }
  });
});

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

  it("keeps the QEMU console off the virtual path and excludes other platforms and composites", () => {
    const screen = (id: string, managed: boolean, node_kind = "windows_desktop") =>
      windowsScreenKind({ id, capabilities: { node_kind, desktop: { is_virtual: managed } } });
    assert.equal(screen("display-0", true), "virtual");
    assert.equal(screen("display-1", false), "physical");
    assert.equal(screen("display-0", true, "mac_os_desktop"), null);
    assert.equal(screen("display-0", false, "linux_desktop"), null);
    assert.equal(screen("desktop-all", true), null);
    assert.equal(screen("all", false), null);
    assert.equal(screen("display-2-stale", true), null);
    assert.equal(windowsScreenKind({ id: "display-0", capabilities: { node_kind: "windows_desktop" } }), null);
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

describe("Physical display changes and restoration", () => {
  it("selects an advertised resolution, corrects DPI once and restores through the Windows reset", async () => {
    let state = { ...monitor, scale_options: [100, 125] };
    const writes: unknown[][] = [];
    const api: Parameters<typeof windowsDriver>[0] = {
      async listRemoteDisplayModes() { return state; },
      async refreshHostTargets() {
        return [{ id: "display-0", status: "online",
          capabilities: { node_kind: "windows_desktop", desktop: { is_virtual: false } } }];
      },
      async setRemoteDisplayResolution(...args) {
        writes.push(args);
        const [, , w, h, , , scale] = args;
        state = { ...state, current: w && h ? [w, h] : monitor.original,
          current_scale_percent: scale ?? 100, scale_options: [100, 125, 150, 200] };
        return "ok";
      },
    };
    const current = () => true;
    const driver = windowsDriver(api, "pc", "display-0", "physical", current, { current: Promise.resolve() });
    const saved: RetinaMode[] = [];
    const run = () => applyRetinaMode(driver, screen, native, current, m => saved.push(m), physical);
    assert.deepEqual(await run(), compatible);
    assert.deepEqual(await run(), compatible);
    assert.deepEqual(saved, [{ width: 1920, height: 1080, scale: 100 }]);
    await restoreRetinaMode(driver, "physical", saved[0], current);
    assert.deepEqual(writes, [
      ["pc", "display-0", 3840, 2160, true, false, 125],
      ["pc", "display-0", 3840, 2160, true, false, 150],
      ["pc", "display-0", 0, 0, null, false, null],
    ]);
    assert.deepEqual(state.current, monitor.original);
    assert.equal(state.current_scale_percent, 100);
  });

  it("does not write invented DPI steps or unsupported sizes on locked displays", async () => {
    const writes: RetinaMode[] = [];
    for (const patch of [
      { supports_hi_dpi: false }, { scale_options: [] }, { scale_options: [0, 250] },
      { scale_options: undefined }, { current_scale_percent: null },
    ]) {
      const driver: RetinaDisplayDriver = {
        read: async () => ({ ...monitor, modes: [], ...patch }),
        write: async (m) => { writes.push(m); },
      };
      await applyRetinaMode(driver, screen, native, () => true, () => assert.ok(false), physical);
    }
    assert.deepEqual(writes, []);
    const driver: RetinaDisplayDriver = {
      read: async () => ({ ...monitor, supports_hi_dpi: false }),
      write: async (m) => { writes.push(m); },
    };
    await applyRetinaMode(driver, screen, native, () => true, () => {}, physical);
    assert.deepEqual(writes, [{ ...compatible, scale: null }]);
  });

  it("restores a prior temporary mode or scale, never a removed mode", async () => {
    const writes: RetinaMode[] = [];
    const driver: RetinaDisplayDriver = {
      read: async () => monitor,
      write: async (m) => { writes.push(m); },
    };
    const reset = (mode: RetinaMode) => restoreRetinaMode(driver, "physical", mode, () => true);
    const dpiOnly = { width: 1920, height: 1080, scale: 125 };
    await reset(compatible);
    await reset(dpiOnly);
    await reset({ ...dpiOnly, scale: 100 });
    await assert.rejects(reset(native), /HIDPI_MODE_UNAVAILABLE/);
    assert.deepEqual(writes, [compatible, dpiOnly]);
  });

  it("waits for an in-flight temporary resolution switch before restoring the monitor", async () => {
    const pending = { current: Promise.resolve() };
    const writes: number[] = [];
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    let state = monitor;
    const api: Parameters<typeof windowsDriver>[0] = {
      async listRemoteDisplayModes() { return state; },
      async refreshHostTargets() {
        return [{ id: "display-0", status: "running",
          capabilities: { node_kind: "windows_desktop", desktop: { is_virtual: false } } }];
      },
      async setRemoteDisplayResolution(_host, _id, w, h) {
        writes.push(w);
        await gate;
        state = w ? { ...monitor, current: [w, h] } : monitor;
        return "ok";
      },
    };
    const driver = () => windowsDriver(api, "pc", "display-0", "physical", () => true, pending);
    const resize = driver().write(compatible);
    const restore = restoreRetinaMode(driver(), "physical",
      { width: 1920, height: 1080, scale: 100 }, () => true);
    release();
    await Promise.all([resize, restore]);
    assert.deepEqual(writes, [3840, 0]);
    assert.deepEqual(state.current, monitor.original);
  });

  it("stops a stale read, mismatched target or changed monitor type before writing", async () => {
    let live = true, managed = false, status = "online";
    let info = monitor;
    const api: Parameters<typeof windowsDriver>[0] = {
      async listRemoteDisplayModes() { return info; },
      async refreshHostTargets() {
        return [{ id: "display-0", status,
          capabilities: { node_kind: "windows_desktop", desktop: { is_virtual: managed } } }];
      },
      async setRemoteDisplayResolution() { assert.ok(false); return ""; },
    };
    const pending = { current: Promise.resolve() };
    const real = windowsDriver(api, "pc", "display-0", "physical", () => live, pending);
    const virtual = windowsDriver(api, "pc", "display-0", "virtual", () => live, pending);
    await assert.rejects(virtual.write(native), /VIRTUAL_DISPLAY_NO_OUTPUT/);
    managed = true;
    await assert.rejects(real.write(compatible), /HIDPI_MODE_UNAVAILABLE/);
    managed = false;
    status = "stopped";
    await assert.rejects(real.write(compatible), /HIDPI_MODE_UNAVAILABLE/);
    info = { ...monitor, target_id: "display-1" };
    await assert.rejects(real.read(), /HIDPI_MODE_UNAVAILABLE/);
    status = "online";
    info = monitor;
    const task = applyRetinaMode(real, screen, native, () => live, () => assert.ok(false), physical);
    live = false;
    assert.equal(await task, null);
  });
});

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
