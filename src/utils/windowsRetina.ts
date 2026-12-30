import type { SavedDisplayResolutionPolicy } from "./displayResolutionPolicy";
import type { RemoteDisplayModesView, StreamQualityPreset } from "../types/remote";
import type { PreferredVideoCodec } from "./stageViewportPreferences";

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

export function isWindowsVirtualScreen(target: {
  id: string;
  capabilities: { node_kind: string; desktop?: { is_virtual?: boolean } | null };
}): boolean {
  // The Windows host only advertises is_virtual for KuKu-managed outputs.
  return /^display-\d+$/.test(target.id) &&
    target.capabilities.node_kind === "windows_desktop" &&
    target.capabilities.desktop?.is_virtual === true;
}

/** Keep explicitly chosen desktop sizes. An existing automatic lower-DPI
 * equivalent of this Mac's workspace can be upgraded without changing layout. */
export function retinaDefault(
  screen: RetinaViewport,
  policy: SavedDisplayResolutionPolicy | null,
  savedScale: number | null
): boolean {
  if (screen.dpr < 1.5 || policy?.scope === "permanent") return false;
  if (!policy || policy.kind === "fit_window") return true;
  if (policy.kind !== "fixed" || !savedScale || savedScale > screen.dpr * 100) return false;
  return Math.abs(policy.width * 100 / savedScale - screen.width) <= 1 &&
    Math.abs(policy.height * 100 / savedScale - screen.height) <= 1;
}

const even = (n: number) => Math.round(n / 2) * 2;

/** Choose a DPI the driver can apply. The desired density is reduced when a
 * smaller mode was actually applied, otherwise the same text would grow. */
export function retinaScale(
  view: RetinaViewport,
  width: number,
  height: number,
  options?: number[]
): number {
  const density = Math.min(view.dpr, width / view.width, height / view.height);
  const desired = Math.max(100, Math.min(200, Math.round(100 * density)));
  const supported = options?.filter((n) => n >= 100 && n <= 200 && Number.isInteger(n));
  const steps = supported?.length ? supported : [100, 125, 150, 175, 200];
  return steps.reduce((best, n) =>
    Math.abs(n - desired) < Math.abs(best - desired) ? n : best);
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
  const limit = maxShortEdge && maxShortEdge >= 600 ? maxShortEdge & ~1 : Infinity;
  // Explicit quality presets describe a whole video frame. A short-edge
  // limit alone would request 5120x1932 even with the 4K preset selected.
  const qualityLongEdge = limit <= 2160 ? Math.floor(limit * 8 / 9) * 2 : Infinity;
  // Bound the backing store to 5K on desktop WebKit and keep both axes even
  // for the video encoder. The fallback also fits common 4K-only encoders.
  const scale = Math.min(
    Math.max(1, Math.min(dpr, 2), 800 / width, 600 / height),
    Math.min(qualityLongEdge, compatibility ? 3840 : 5120) / longEdge,
    (compatibility ? 2160 : 2880) / shortEdge,
    4320 / height, // MttVDD also has a fixed height ceiling in portrait.
    limit / shortEdge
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

/** Windows can snap to a supported mode or expose a different set of DPI
 * steps after switching. Read back the actual dimensions before correcting
 * the scale once. Never retry the same rejected request indefinitely. */
export async function applyRetinaMode(
  driver: RetinaDisplayDriver,
  view: RetinaViewport,
  requested: RetinaMode,
  current: () => boolean,
  remember: (before: RetinaMode) => void
): Promise<RetinaMode | null> {
  let info = await driver.read();
  if (!current()) return null;
  const before = readRetinaMode(info);
  remember(before);
  if (sameRetinaMode(before, requested)) return before;
  await driver.write(requested);
  if (!current()) return null;
  info = await driver.read();
  if (!current()) return null;
  const applied = readRetinaMode(info);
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
