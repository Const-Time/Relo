import { useEffect, useMemo, useRef, useState } from "react";
import { remoteApi } from "../api/remote";
import { logDiag } from "../utils/diagLogger";
import type { SavedDisplayResolutionPolicy } from "../utils/displayResolutionPolicy";
import {
  applyRetinaMode,
  createResizeQueue,
  isWindowsVirtualScreen,
  largerThan4k,
  planRetinaMode,
  retinaDefault,
  retinaFrameMatches,
  retinaPixelPercent,
  sameRetinaMode,
  type RetinaDisplayDriver,
  type RetinaFrame,
  type RetinaMode,
  type RetinaViewport,
} from "../utils/windowsRetina";

interface Options {
  hostId: string;
  targetId: string;
  eligible: boolean;
  adaptive: boolean;
  connected: boolean;
  suspended: boolean;
  fullscreen: boolean;
  view: RetinaViewport;
  reconnect: number;
  policy: SavedDisplayResolutionPolicy | null;
  savedScale: number | null;
  stream: RetinaFrame;
  maxShortEdge: number | null;
  onApplied: () => void;
  onFailure: (error: unknown) => void;
}

function readPreference(key: string): boolean | null {
  try {
    const raw = window.localStorage.getItem(key);
    return raw === "on" ? true : raw === "off" ? false : null;
  } catch {
    return null;
  }
}

function virtualDriver(hostId: string, targetId: string, current: () => boolean): RetinaDisplayDriver {
  return {
    async read() {
      const info = await remoteApi.listRemoteDisplayModes(hostId, targetId);
      if (info.target_id !== targetId || !info.current.every((v) => Number.isFinite(v) && v > 0)) {
        throw new Error("VIRTUAL_DISPLAY_NO_OUTPUT");
      }
      return info;
    },
    async write(mode) {
      // A reloaded IDD may change screen numbering. Recheck just before each
      // write so the QEMU console never inherits a virtual-screen request.
      const targets = await remoteApi.refreshHostTargets(hostId);
      if (!current()) return;
      if (!targets.some((t) => t.id === targetId && isWindowsVirtualScreen(t))) {
        throw new Error("VIRTUAL_DISPLAY_NO_OUTPUT");
      }
      await remoteApi.setRemoteDisplayResolution(
        hostId, targetId, mode.width, mode.height,
        mode.scale === null ? null : mode.scale > 100, false, mode.scale
      );
    },
  };
}

export function useWindowsRetina(options: Options) {
  const { hostId, targetId, eligible, adaptive, connected, suspended, fullscreen,
    view, reconnect, policy, savedScale, maxShortEdge } = options;
  const key = `${hostId}::${targetId}`;
  const storageKey = "kuku.remote.windowsRetina.v1:" + key;
  const [preferences, setPreferences] = useState<Record<string, boolean>>({});
  const saved = useMemo(() => eligible ? readPreference(storageKey) : null, [eligible, storageKey]);
  // Decide once per monitor. A drag from a Retina screen to a 1x screen
  // should still update Windows, even though the new screen has a lower DPR.
  const auto = useMemo(() => eligible && retinaDefault({
    width: window.screen.width, height: window.screen.height, dpr: window.devicePixelRatio || 1,
  }, policy, savedScale), [eligible, key, policy, savedScale]);
  const [manualScreens, setManualScreens] = useState<Set<string>>(() => new Set());
  const preference = preferences[key] ?? saved;
  const disabledByUser = eligible && (preference === false || manualScreens.has(key));
  const enabled = eligible && adaptive && !disabledByUser && (preference ?? auto);
  const latest = useRef(options);
  latest.current = options;
  const [limitedKey, setLimitedKey] = useState("");
  const [streamHint, setStreamHint] = useState<{ key: string; native: boolean } | null>(null);
  const original = useRef(new Map<string, RetinaMode>());
  const compatibility = useRef(new Set<string>());
  const cancel = useRef<(() => void) | null>(null);
  const reschedule = useRef<(() => void) | null>(null);

  useEffect(() => () => {
    cancel.current?.();
    cancel.current = null;
  }, [key, connected, reconnect]);

  function setEnabled(value: boolean, restore = false, temporary = false) {
    if (!eligible || (enabled && value)) return;
    cancel.current?.();
    setManualScreens((prev) => {
      const next = new Set(prev);
      if (temporary && !value) next.add(key);
      else next.delete(key);
      return next;
    });
    if (!temporary) {
      setPreferences((prev) => ({ ...prev, [key]: value }));
      try {
        window.localStorage.setItem(storageKey, value ? "on" : "off");
      } catch {
        // The in-memory choice still works when storage is unavailable.
      }
    }
    compatibility.current.delete(key);
    setLimitedKey("");
    setStreamHint(null);
    const before = original.current.get(key);
    original.current.delete(key);
    if (!value && restore && before && connected && !suspended) {
      let cancelled = false;
      cancel.current = () => { cancelled = true; };
      const current = () => !cancelled && latest.current.hostId === hostId &&
        latest.current.targetId === targetId && latest.current.connected &&
        latest.current.eligible && !latest.current.suspended;
      void virtualDriver(hostId, targetId, current).write(before).then(() => {
        if (!current()) return;
        latest.current.onApplied();
        void remoteApi.refreshHostTargets(hostId).catch(() => {});
        void remoteApi.requestRemoteKeyframe(hostId).catch(() => {});
      }).catch((error) => { if (current()) latest.current.onFailure(error); });
    }
  }

  useEffect(() => {
    if (!connected) {
      original.current.clear();
      compatibility.current.clear();
      setManualScreens((prev) => prev.size ? new Set() : prev);
      setLimitedKey("");
      setStreamHint(null);
    }
  }, [connected]);

  useEffect(() => {
    setStreamHint(null);
    if (!enabled || !connected || suspended) return;
    let disposed = false;
    let debounce: number | undefined;
    let watchdog: number | undefined;
    let last: RetinaMode | null = null;
    const visible = () => !disposed && document.visibilityState !== "hidden" &&
      latest.current.hostId === hostId && latest.current.targetId === targetId &&
      latest.current.eligible && latest.current.adaptive &&
      latest.current.connected && !latest.current.suspended;
    const queue = createResizeQueue<RetinaViewport>(async (viewport, isLatest) => {
      const current = () => visible() && isLatest();
      if (!current()) return;
      const cap = latest.current.maxShortEdge;
      const mode = planRetinaMode(viewport, cap, compatibility.current.has(key));
      if (!mode) return;
      const driver = virtualDriver(hostId, targetId, current);
      let readOk = false;
      const remember = (before: RetinaMode) => {
        readOk = true;
        if (!original.current.has(key)) original.current.set(key, before);
      };
      let applied: RetinaMode | null;
      try {
        applied = await applyRetinaMode(driver, viewport, mode, current, remember);
      } catch (error) {
        if (!current() || !readOk || String(error).includes("VIRTUAL_DISPLAY_NO_OUTPUT") ||
            !largerThan4k(mode.width, mode.height) ||
            compatibility.current.has(key)) throw error;
        compatibility.current.add(key);
        const smaller = planRetinaMode(viewport, cap, true);
        if (!smaller) throw error;
        last = smaller;
        applied = await applyRetinaMode(driver, viewport, smaller, current, remember);
      }
      if (!applied || !current()) return;
      const limited = !sameRetinaMode(applied, mode) ||
        applied.width + 2 < viewport.width * viewport.dpr ||
        applied.height + 2 < viewport.height * viewport.dpr;
      setLimitedKey(limited ? key : "");
      const native = largerThan4k(applied.width, applied.height);
      setStreamHint({ key, native });
      logDiag("info", "video.retina",
        `viewport=${Math.round(viewport.width * viewport.dpr)}x${Math.round(viewport.height * viewport.dpr)} ` +
        `requested=${mode.width}x${mode.height} applied=${applied.width}x${applied.height} ` +
        `dpi=${applied.scale ?? "unknown"} compatibility=${compatibility.current.has(key)}`);
      latest.current.onApplied();
      void remoteApi.refreshHostTargets(hostId).catch(() => {});
      void remoteApi.requestRemoteKeyframe(hostId).catch(() => {});

      // A successful mode change doesn't prove that a GPU encoder/decoder
      // can deliver >4K. Only attempt the smaller mode once per connection.
      if (native && !compatibility.current.has(key)) {
        watchdog = window.setTimeout(() => {
          if (!current()) return;
          const frame = latest.current.stream;
          const matches = retinaFrameMatches(applied, frame, key);
          const received = frame.sessionKey === key ? `${frame.w}x${frame.h}` : "pending";
          logDiag(matches ? "info" : "warn", "video.retina",
            `applied=${applied.width}x${applied.height} received=${received} fallback=${!matches}`);
          if (matches) return;
          compatibility.current.add(key);
          last = null;
          schedule();
        }, 8000);
      }
    }, (error) => {
      if (visible()) {
        setLimitedKey(key);
        setStreamHint(null);
        latest.current.onFailure(error);
      }
    });

    function schedule() {
      window.clearTimeout(debounce);
      if (!visible()) {
        window.clearTimeout(watchdog);
        queue.cancel();
        last = null;
        return;
      }
      debounce = window.setTimeout(() => {
        if (!visible()) return;
        const { view, maxShortEdge } = latest.current;
        const mode = planRetinaMode(view, maxShortEdge, compatibility.current.has(key));
        if (!mode || sameRetinaMode(last, mode)) return;
        last = mode;
        // Release dual AVC before asking Windows for a mode larger than 4K.
        if (largerThan4k(mode.width, mode.height)) setStreamHint({ key, native: true });
        window.clearTimeout(watchdog);
        void queue.schedule(view);
      }, 380);
    }

    const stop = () => {
      disposed = true;
      queue.cancel();
      window.clearTimeout(debounce);
      window.clearTimeout(watchdog);
    };
    cancel.current = stop;
    reschedule.current = schedule;
    document.addEventListener("visibilitychange", schedule);
    schedule();
    return () => {
      stop();
      document.removeEventListener("visibilitychange", schedule);
      if (cancel.current === stop) cancel.current = null;
      if (reschedule.current === schedule) reschedule.current = null;
    };
  }, [enabled, connected, suspended, reconnect, key, hostId, targetId]);

  // Reuse the stage's measured content box. Keep the same RPC queue across
  // fullscreen transitions, monitor/DPR changes and quality-limit changes.
  useEffect(() => {
    reschedule.current?.();
  }, [fullscreen, view.width, view.height, view.dpr, maxShortEdge]);

  const active = enabled && connected && !suspended;
  const hint = active && streamHint?.key === key ? streamHint : null;
  const pixelPercent = active ? retinaPixelPercent(view, options.stream, key) : null;
  return {
    enabled, disabledByUser, setEnabled, pixelPercent,
    limited: limitedKey === key || (pixelPercent !== null && pixelPercent < 100),
    textKey: hint && !hint.native ? key : "",
    nativeKey: hint?.native ? key : "",
  };
}
