import type { SavedDisplayResolutionPolicy } from "./displayResolutionPolicy";
import type { RemoteDisplayModesView, StreamQualityPreset } from "../types/remote";
import type { FitWindowDisplayTarget, PreferredVideoCodec } from "./stageViewportPreferences";

export interface RetinaViewport {
  width: number;
  height: number;
  dpr: number;
}

export interface RetinaMode {
  width: number;
  height: number;
  scale: number | null;
}

export interface RetinaControl {
  enabled: boolean;
  limited: boolean;
  pixelPercent?: number | null;
  preferNative?: boolean;
  onChange: (enabled: boolean, restore?: boolean) => void;
}

export interface RetinaFrame {
  w: number;
  h: number;
  sessionKey?: string;
}

/** Linear pixel coverage of the fitted picture, not Windows' DPI setting.
 * Cached tab snapshots and late frames from other displays are ineligible. */
export function retinaPixelPercent(
  view: RetinaViewport, frame: RetinaFrame, key: string
): number | null {
  const width = view.width * view.dpr;
  const height = view.height * view.dpr;
  if (!key || frame.sessionKey !== key ||
      ![width, height, frame.w, frame.h].every((n) => Number.isFinite(n) && n > 0)) return null;
  // Adaptive fit is constrained by the axis with the larger frame/view ratio.
  const ratio = Math.max(frame.w / width, frame.h / height);
  return Math.max(1, Math.round(100 * ratio));
}

export function retinaFrameMatches(mode: RetinaMode, frame: RetinaFrame, key: string): boolean {
  return !!key && frame.sessionKey === key &&
    Math.abs(frame.w - mode.width) <= 16 && Math.abs(frame.h - mode.height) <= 16;
}

export type WindowsScreenKind = "physical" | "virtual";

interface WindowsScreenTarget {
  id: string;
  capabilities: { node_kind: string; desktop?: { is_virtual?: boolean } | null };
}

/** Only KuKu-managed monitors may receive arbitrary virtual display timings.
 * On older hosts a missing is_virtual flag also requires the physical path. */
export function windowsScreenKind(target: WindowsScreenTarget): WindowsScreenKind | null {
  const { node_kind, desktop } = target.capabilities;
  if (!/^display-\d+$/.test(target.id) || node_kind !== "windows_desktop" || !desktop) return null;
  return desktop.is_virtual === true ? "virtual" : "physical";
}

export function retinaDisplayForController(
  target: WindowsScreenTarget,
  controller: { platform: string; mobile: boolean; web: boolean; fitTarget: FitWindowDisplayTarget }
): WindowsScreenKind | null {
  if (controller.mobile || controller.web ||
      !/^(?:macos|macintel|mac|darwin|windows|win32|win64)$/i.test(controller.platform)) return null;
  const kind = windowsScreenKind(target);
  // The virtual-only preference promises never to change a physical monitor.
  return kind === "physical" && controller.fitTarget !== "physical" ? null : kind;
}

/** Display indices can be reassigned when a virtual display is unplugged. */
export function retinaTargetKey(session: string, kind: WindowsScreenKind): string {
  return kind === "physical" ? "physical:" + session : session;
}

/** Keep explicitly chosen desktop sizes. An existing automatic lower-DPI
 * equivalent of the controller's workspace can be upgraded without changing layout. */
export function retinaDefault(
  screen: RetinaViewport,
  policy: SavedDisplayResolutionPolicy | null,
  savedScale: number | null
): boolean {
  if (screen.dpr < 1.25 || policy?.scope === "permanent") return false;
  if (!policy || policy.kind === "fit_window") return true;
  if (policy.kind !== "fixed" || !savedScale || savedScale > screen.dpr * 100) return false;
  return Math.abs(policy.width * 100 / savedScale - screen.width) <= 1 &&
    Math.abs(policy.height * 100 / savedScale - screen.height) <= 1;
}

const even = (n: number) => Math.round(n / 2) * 2;
const supportedScale = (n: number) => n >= 100 && n <= 200 && Number.isInteger(n);

function closestScale(density: number, steps: number[]): number {
  const desired = Math.max(100, Math.min(200, Math.round(100 * density)));
  return steps.reduce((best, n) =>
    Math.abs(n - desired) < Math.abs(best - desired) ? n : best);
}

/** Choose a DPI the driver can apply. The desired density is reduced when a
 * smaller mode was actually applied, otherwise the same text would grow. */
export function retinaScale(
  view: RetinaViewport,
  width: number,
  height: number,
  options?: number[]
): number {
  const density = Math.min(view.dpr, width / view.width, height / view.height);
  const supported = options?.filter(supportedScale);
  return closestScale(density, supported?.length ? supported : [100, 125, 150, 175, 200]);
}

function retinaLimits(maxShortEdge: number | null, compatibility: boolean) {
  const limit = maxShortEdge && maxShortEdge >= 600 ? maxShortEdge & ~1 : Infinity;
  // A short-edge limit alone would allow 5120x1932 with the 4K preset.
  const qualityLongEdge = limit <= 2160 ? Math.floor(limit * 8 / 9) * 2 : Infinity;
  return {
    long: Math.min(qualityLongEdge, compatibility ? 3840 : 5120),
    short: Math.min(limit, compatibility ? 2160 : 2880),
  };
}

export function planRetinaMode(
  view: RetinaViewport,
  maxShortEdge: number | null = null,
  compatibility = false
): RetinaMode | null {
  const { width, height, dpr } = view;
  if (![width, height, dpr].every(Number.isFinite) || width < 320 || height < 240 || dpr <= 0) {
    return null;
  }
  const longEdge = Math.max(width, height);
  const shortEdge = Math.min(width, height);
  const limits = retinaLimits(maxShortEdge, compatibility);
  const scale = Math.min(
    Math.max(1, Math.min(dpr, 2), 800 / width, 600 / height),
    limits.long / longEdge,
    limits.short / shortEdge,
    4320 / height // MttVDD also has a fixed height ceiling in portrait.
  );
  const w = Math.max(800, even(width * scale));
  const h = Math.max(600, even(height * scale));
  return { width: w, height: h, scale: retinaScale(view, w, h) };
}

export function largerThan4k(w: number, h: number): boolean {
  return Math.max(w, h) > 3840 || Math.min(w, h) > 2160;
}

/** KuKu transmits full chroma as two H.264 streams. Keep the original
 * single-stream codec on larger desktops and on constrained connections. */
export function shouldUseRetinaText(options: {
  appliedKey: string;
  activeKey: string;
  nativeKey?: string;
  manual?: boolean;
  directLan: boolean;
  hardwareH264: boolean;
  supports444: boolean;
  hybrid: boolean;
  dataSaver: boolean;
  optedOut: boolean;
  codec: PreferredVideoCodec;
  preset: StreamQualityPreset;
  bitrateMbps: number | null;
}): boolean {
  // A saved 4:4:4 preference must not force a 5K desktop through the AVC
  // encoder's 4096-pixel limit. It resumes on smaller windows and other hosts.
  if (options.nativeKey && options.nativeKey === options.activeKey) return false;
  if (options.manual) return true;
  return Boolean(options.appliedKey) && options.appliedKey === options.activeKey &&
    options.directLan && options.hardwareH264 && options.supports444 &&
    !options.hybrid && !options.dataSaver && !options.optedOut &&
    (options.codec === "auto" || options.codec === "h264") &&
    (options.preset === "auto" || options.preset === "original") &&
    (options.bitrateMbps === null || options.bitrateMbps >= 30);
}

export function readRetinaMode(info: RemoteDisplayModesView): RetinaMode {
  const [width, height] = info.current;
  return { width, height, scale: info.current_scale_percent ?? null };
}

export function sameRetinaMode(a: RetinaMode | null, b: RetinaMode): boolean {
  return a?.width === b.width && a.height === b.height && a.scale === b.scale;
}

export interface RetinaDisplayDriver {
  read: () => Promise<RemoteDisplayModesView>;
  write: (mode: RetinaMode) => Promise<void>;
}

type WindowsDisplayApi = Pick<typeof import("../api/remote").remoteApi,
  "listRemoteDisplayModes" | "setRemoteDisplayResolution"> & {
  refreshHostTargets: (hostId: string) => Promise<(WindowsScreenTarget & { status: string })[]>;
};

export function windowsDriver(
  remoteApi: WindowsDisplayApi,
  hostId: string, targetId: string, display: WindowsScreenKind, current: () => boolean,
  pending: { current: Promise<void> }
): RetinaDisplayDriver {
  const unavailable = display === "virtual" ? "VIRTUAL_DISPLAY_NO_OUTPUT" : "HIDPI_MODE_UNAVAILABLE";
  return {
    async read() {
      await pending.current;
      const info = await remoteApi.listRemoteDisplayModes(hostId, targetId);
      if (info.target_id !== targetId || info.current.length !== 2 ||
          !info.current.every((v) => Number.isInteger(v) && v > 0)) {
        throw new Error(unavailable);
      }
      return info;
    },
    write(mode) {
      // An in-flight resize must finish before a restore. Recheck the current
      // output type after every topology refresh, including when restoring.
      const write = pending.current.then(async () => {
        if (!current()) return;
        const targets = await remoteApi.refreshHostTargets(hostId);
        if (!current()) return;
        if (!targets.some((t) => t.id === targetId && windowsScreenKind(t) === display &&
            (t.status === "online" || t.status === "running"))) throw new Error(unavailable);
        await remoteApi.setRemoteDisplayResolution(
          hostId, targetId, mode.width, mode.height,
          mode.scale === null ? null : mode.scale > 100, false, mode.scale
        );
      });
      pending.current = write.catch(() => {});
      return write;
    },
  };
}

export async function restoreRetinaMode(
  driver: RetinaDisplayDriver, kind: WindowsScreenKind, before: RetinaMode, current: () => boolean
): Promise<void> {
  if (kind === "virtual") return driver.write(before);
  const info = await driver.read();
  if (!current()) return;
  const [w, h] = info.current;
  const sameSize = w === before.width && h === before.height;
  if (!sameSize && info.original[0] === before.width && info.original[1] === before.height) {
    // The Windows host saved timing, orientation and DPI for the first temporary
    // change. Its reset command restores the full mode, including refresh rate.
    return driver.write({ width: 0, height: 0, scale: null });
  }
  // A session may already have a temporary resolution when Retina is enabled.
  // Restore that exact mode only if the current monitor still supports it.
  if (!sameSize && !info.modes.some((m) => m.width === before.width && m.height === before.height)) {
    throw new Error("HIDPI_MODE_UNAVAILABLE");
  }
  const scale = info.supports_hi_dpi !== false && before.scale &&
    info.scale_options?.includes(before.scale) ? before.scale : null;
  if (!sameSize || (scale !== null && scale !== info.current_scale_percent)) {
    await driver.write({ ...before, scale });
  }
}

interface PhysicalLimits {
  maxShortEdge: number | null;
  compatibility: boolean;
}

function physicalScale(view: RetinaViewport, info: RemoteDisplayModesView, w: number, h: number) {
  // RDP and fixed-DPI adapters may report the current scale but no writable steps.
  const steps = info.scale_options?.filter(supportedScale);
  if (info.supports_hi_dpi === false || !info.current_scale_percent || !steps?.length) return null;
  // The fitted desktop can have letterboxing. Use the axis that fills the window.
  const fit = Math.max(w / view.width, h / view.height);
  return closestScale(Math.min(view.dpr, fit), steps);
}

/** A real monitor can only select a reported mode. Preserve its orientation,
 * prefer its original aspect ratio and avoid switching back and forth when a
 * toolbar or window border moves the viewport across a midpoint. */
export function physicalRetinaMode(
  view: RetinaViewport, info: RemoteDisplayModesView, requested: RetinaMode, limits: PhysicalLimits
): RetinaMode {
  const cap = retinaLimits(limits.maxShortEdge, limits.compatibility);
  const [cw, ch] = info.current;
  const [ow, oh] = info.original;
  const aspect = ow > 0 && oh > 0 ? ow / oh : cw / ch;
  let width = cw, height = ch, best = Infinity;
  for (const { width: w, height: h } of [{ width: cw, height: ch }, ...info.modes]) {
    if (!Number.isInteger(w) || !Number.isInteger(h) || Math.min(w, h) < 600 ||
        (w < h) !== (cw < ch) || Math.max(w, h) > cap.long || Math.min(w, h) > cap.short) continue;
    const coverage = Math.max(w / requested.width, h / requested.height);
    const score = Math.abs(Math.log(coverage)) + Math.abs(Math.log((w / h) / aspect)) +
      (w === cw && h === ch ? 0 : 0.04);
    if (score < best) {
      width = w;
      height = h;
      best = score;
    }
  }
  // If nothing fits the quality limit, keep the current timing. The stream
  // can still be downscaled by the encoder without inventing a monitor mode.
  return { width, height, scale: physicalScale(view, info, width, height) };
}

/** Windows can snap to a supported mode or expose a different set of DPI
 * steps after switching. Read back the actual dimensions before correcting
 * the scale once. Never retry the same rejected request indefinitely. */
export async function applyRetinaMode(
  driver: RetinaDisplayDriver,
  view: RetinaViewport,
  requested: RetinaMode,
  current: () => boolean,
  remember: (before: RetinaMode, planned: RetinaMode) => void,
  physical?: PhysicalLimits
): Promise<RetinaMode | null> {
  let info = await driver.read();
  if (!current()) return null;
  const before = readRetinaMode(info);
  const mode = physical ? physicalRetinaMode(view, info, requested, physical) : requested;
  const unchanged = before.width === mode.width && before.height === mode.height &&
    (mode.scale === null || before.scale === mode.scale);
  if (physical && unchanged) return before;
  remember(before, mode);
  if (unchanged) return before;
  await driver.write(mode);
  if (!current()) return null;
  info = await driver.read();
  if (!current()) return null;
  const applied = readRetinaMode(info);
  if (physical) {
    // Unlike the virtual driver, never synthesize a smaller resolution to
    // compensate for a locked DPI. Only correct a newly available scale step.
    const scale = physicalScale(view, info, applied.width, applied.height);
    if (scale === null || scale === applied.scale || scale === mode.scale) return applied;
    await driver.write({ ...applied, scale });
    if (!current()) return null;
    info = await driver.read();
    return current() ? readRetinaMode(info) : null;
  }
  const ideal = retinaScale(view, applied.width, applied.height);
  const pct = retinaScale(view, applied.width, applied.height, info.scale_options);
  let correction: RetinaMode | null = null;
  if (applied.scale != null && applied.scale >= 100 && applied.scale < ideal &&
      (pct <= applied.scale || (pct === requested.scale && pct === ideal))) {
    // Some IDD/Windows combinations accept 5K but keep e.g. 150% scaling.
    // Preserve the logical workspace at the working scale in one bounded step.
    const readable = planRetinaMode({ ...view, dpr: applied.scale / 100 });
    if (readable && readable.width <= applied.width && readable.height <= applied.height &&
        (readable.width < applied.width || readable.height < applied.height)) {
      correction = { ...readable, scale: applied.scale };
    }
  } else if (info.scale_options?.includes(pct) && applied.scale !== pct &&
             (pct !== requested.scale || applied.width !== requested.width ||
               applied.height !== requested.height)) {
    correction = { ...applied, scale: pct };
  }
  if (correction) {
    await driver.write(correction);
    if (!current()) return null;
    info = await driver.read();
  }
  return current() ? readRetinaMode(info) : null;
}

/** At most one asynchronous mode switch at a time. During an RPC, collapse
 * resize events to the last settled viewport, including a return to the
 * original size. An obsolete completion may never start a second RPC. */
export function createResizeQueue<T>(
  run: (value: T, current: () => boolean) => Promise<void>,
  onError: (error: unknown) => void
) {
  let pending: { value: T } | null = null;
  let running = false;
  let version = 0;

  async function drain() {
    if (running) return;
    running = true;
    try {
      while (pending) {
        const { value } = pending;
        pending = null;
        const revision = version;
        const current = () => revision === version;
        try {
          await run(value, current);
        } catch (error) {
          if (current()) onError(error);
        }
      }
    } finally {
      running = false;
    }
  }
  return {
    schedule(value: T) {
      version++;
      pending = { value };
      return drain();
    },
    cancel() {
      version++;
      pending = null;
    },
  };
}
