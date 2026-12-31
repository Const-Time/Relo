import { useEffect, useMemo, useRef, useState } from "react";
import { remoteApi } from "../api/remote";
import { logDiag } from "../utils/diagLogger";
import type { SavedDisplayResolutionPolicy } from "../utils/displayResolutionPolicy";
import {
  applyRetinaMode,
  createResizeQueue,
  largerThan4k,
  planRetinaMode,
  retinaDefault,
  retinaFrameMatches,
  retinaPixelPercent,
  retinaTargetKey,
  restoreRetinaMode,
  sameRetinaMode,
  windowsDriver,
  type RetinaFrame,
  type RetinaMode,
  type RetinaViewport,
  type WindowsScreenKind,
} from "../utils/windowsRetina";

interface Options {
  hostId: string;
  targetId: string;
  display: WindowsScreenKind | null;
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

export function useWindowsRetina(options: Options) {
  const { hostId, targetId, display, adaptive, connected, suspended, fullscreen,
    view, reconnect, policy, savedScale, maxShortEdge } = options;
  const session = `${hostId}::${targetId}`;
  const key = display ? retinaTargetKey(session, display) : "";
  const pending = useRef(Promise.resolve());
  const storageKey = "kuku.remote.windowsRetina.v1:" + key;
  const [preferences, setPreferences] = useState<Record<string, boolean>>({});
  const virtual = display === "virtual";
  const saved = useMemo(() => virtual ? readPreference(storageKey) : null, [virtual, storageKey]);
  // Decide once per monitor. A drag from a Retina screen to a 1x screen
  // should still update Windows, even though the new screen has a lower DPR.
  const auto = useMemo(() => virtual && retinaDefault({
    width: window.screen.width, height: window.screen.height, dpr: window.devicePixelRatio || 1,
  }, policy, savedScale), [virtual, key, policy, savedScale]);
  // Changing a real display affects anyone at the host. Require an explicit
  // opt-in per session, independent of any virtual display with the same ID.
  const [sessionOverrides, setSessionOverrides] = useState<Record<string, boolean>>({});
  const preference = sessionOverrides[key] ?? preferences[key] ?? saved;
  const disabledByUser = virtual && preference === false;
  const enabled = !!display && adaptive && (preference ?? auto);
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
    if (!display || (enabled && value)) return;
    cancel.current?.();
    setSessionOverrides((prev) => {
      const next = { ...prev };
      if (!virtual || temporary) next[key] = value;
      else delete next[key];
      return next;
    });
    if (virtual && !temporary) {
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
        latest.current.display === display && !latest.current.suspended;
      const driver = windowsDriver(remoteApi, hostId, targetId, display, current, pending);
      void restoreRetinaMode(driver, display, before, current).then(() => {
        if (!current()) return;
        latest.current.onApplied();
        void remoteApi.refreshHostTargets(hostId).catch(() => {});
        void remoteApi.requestRemoteKeyframe(hostId).catch(() => {});
      }).catch((error) => { if (current()) latest.current.onFailure(error); });
    }
  }

  // Keyboard zoom and trackpad gestures can leave adaptive mode without
  // going through the toolbar. Release the physical override in that case too.
  useEffect(() => {
    if (display === "physical" && preference && !adaptive && connected && !suspended) {
      setEnabled(false, true);
    }
  }, [display, key, preference, adaptive, connected, suspended]);

  useEffect(() => {
    if (!connected) {
      original.current.clear();
      compatibility.current.clear();
      setSessionOverrides({});
      setLimitedKey("");
      setStreamHint(null);
    }
  }, [connected]);

  useEffect(() => {
    setStreamHint(null);
    if (!display || !enabled || !connected || suspended) return;
    let disposed = false;
    let debounce: number | undefined;
    let watchdog: number | undefined;
    let last: RetinaMode | null = null;
    let lastCap: number | null = null;
    const visible = () => !disposed && document.visibilityState !== "hidden" &&
      latest.current.hostId === hostId && latest.current.targetId === targetId &&
      latest.current.display === display && latest.current.adaptive &&
      latest.current.connected && !latest.current.suspended;
    const queue = createResizeQueue<RetinaViewport>(async (viewport, isLatest) => {
      const current = () => visible() && isLatest();
      if (!current()) return;
      const cap = latest.current.maxShortEdge;
      const mode = planRetinaMode(viewport, cap, compatibility.current.has(key));
      if (!mode) return;
      const driver = windowsDriver(remoteApi, hostId, targetId, display, current, pending);
      let attemptedNative = false;
      const remember = (before: RetinaMode, planned: RetinaMode) => {
        attemptedNative = largerThan4k(planned.width, planned.height);
        // Release dual AVC only if the monitor actually offers a >4K timing.
        if (attemptedNative) setStreamHint({ key, native: true });
        if (!original.current.has(key)) original.current.set(key, before);
      };
      const apply = (request: RetinaMode) => applyRetinaMode(
        driver, viewport, request, current, remember,
        display === "physical" ? { maxShortEdge: cap, compatibility: compatibility.current.has(key) } : undefined
      );
      let applied: RetinaMode | null;
      try {
        applied = await apply(mode);
      } catch (error) {
        if (!current() || !attemptedNative || /VIRTUAL_DISPLAY_NO_OUTPUT|HIDPI_MODE_UNAVAILABLE/.test(String(error)) ||
            compatibility.current.has(key)) throw error;
        compatibility.current.add(key);
        const smaller = planRetinaMode(viewport, cap, true);
        if (!smaller) throw error;
        last = smaller;
        applied = await apply(smaller);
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
          const matches = retinaFrameMatches(applied, frame, session);
          const received = frame.sessionKey === session ? `${frame.w}x${frame.h}` : "pending";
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
        if (!mode || (sameRetinaMode(last, mode) && lastCap === maxShortEdge)) return;
        last = mode;
        lastCap = maxShortEdge;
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
  }, [enabled, connected, suspended, reconnect, key, session, display, hostId, targetId]);

  // Reuse the stage's measured content box. Keep the same RPC queue across
  // fullscreen transitions, monitor/DPR changes and quality-limit changes.
  useEffect(() => {
    reschedule.current?.();
  }, [fullscreen, view.width, view.height, view.dpr, maxShortEdge]);

  const active = enabled && connected && !suspended;
  const hint = active && streamHint?.key === key ? streamHint : null;
  const pixelPercent = active ? retinaPixelPercent(view, options.stream, session) : null;
  return {
    enabled, disabledByUser, setEnabled, pixelPercent,
    limited: limitedKey === key || (pixelPercent !== null && pixelPercent < 100),
    textKey: hint && !hint.native ? key : "",
    nativeKey: hint?.native ? key : "",
  };
}
