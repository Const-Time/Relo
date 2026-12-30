import { createContext, useCallback, useContext, useEffect, useLayoutEffect, useRef, useState,
  type Dispatch, type SetStateAction } from "react";
import { Video, VideoOff, Clock3, LoaderCircle, RefreshCw } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { remoteApi } from "../api/remote";
import type { ConnectedHostView } from "../types/remote";
import { cameraArmDelay, CameraHeartbeat, type CameraDesktop } from "../utils/cameraUplink";
import { DecisionDialog } from "./DecisionDialog";
import { KrSelect } from "./KrSelect";

type Devices = Awaited<ReturnType<typeof remoteApi.listUplinkCameras>>;
type Selection = Parameters<typeof remoteApi.startCameraUplink>[0]["selection"];
type Phase = Awaited<ReturnType<typeof remoteApi.updateCameraUplink>> | "starting";
type Lease = {
  request: string;
  remember: boolean;
  heartbeat: CameraHeartbeat;
  expired: boolean;
  phase: Phase;
  startedAt: number;
};
export const CameraDesktopContext = createContext<Dispatch<SetStateAction<CameraDesktop | null>> | null>(null);
type Props = {
  host: ConnectedHostView;
  targetId: string;
  t: (key: string, params?: Record<string, string | number>) => string;
  toast?: (message: string) => void;
  onOpen: () => void;
};

function failure(error: unknown): string {
  const message = String(error);
  if (message.includes("camera_permission")) return "permission";
  if (message.includes("camera_busy_remote")) return "busyRemote";
  if (message.includes("camera_releasing")) return "releasing";
  if (message.includes("camera_busy")) return "busy";
  if (message.includes("camera_disabled")) return "disabled";
  if (message.includes("camera_open")) return "openFailed";
  if (message.includes("camera_stopped")) return "stopped";
  if (message.includes("camera_preference")) return "preferenceError";
  return "unavailable";
}

// The stage keys this component by host and target. Never renew a lease for a
// different tab, even if a pending device-discovery or start resolves late.
export function CameraShareButton({ host, targetId, t, toast, onOpen }: Props) {
  const hostId = host.host_id;
  const [open, setOpen] = useState(false);
  const [devices, setDevices] = useState<Devices>([]);
  const [deviceId, setDeviceId] = useState("");
  const [height, setHeight] = useState("720");
  const [message, setMessage] = useState("");
  const [loading, setLoading] = useState(false);
  const [phase, setPhase] = useState<Phase>("stopped");
  const [saved, setSaved] = useState<boolean | null>(null);
  const [remember, setRemember] = useState(false);
  const epoch = useRef(0);
  const lease = useRef<Lease | null>(null);
  const shortLeases = useRef(0);
  const setCameraDesktop = useContext(CameraDesktopContext);
  const armed = phase !== "stopped";
  useLayoutEffect(() => {
    if (!armed || !setCameraDesktop) return;
    const desktop = { hostId, targetId };
    setCameraDesktop(desktop);
    return () => setCameraDesktop(current => current === desktop ? null : current);
  }, [armed, hostId, targetId, setCameraDesktop]);
  const feedback = useRef({ t, toast });
  feedback.current = { t, toast };
  const notify = useCallback((key: string) => {
    feedback.current.toast?.(feedback.current.t(`cameraUplink.${key}`));
  }, []);

  const release = useCallback(() => {
    ++epoch.current;
    const current = lease.current;
    lease.current = null;
    if (current) void remoteApi.updateCameraUplink(current.request, true).catch(() => {});
  }, []);

  const arm = useCallback(async (selection: Selection, recovering = false) => {
    if (lease.current) return;
    if (!recovering) shortLeases.current = 0;
    const request = crypto.getRandomValues(new Uint32Array(4)).join("-");
    const current: Lease = {
      request, remember: selection?.remember ?? true, heartbeat: new CameraHeartbeat(), expired: false,
      phase: recovering ? "recovering" : "starting", startedAt: 0,
    };
    lease.current = current;
    setMessage("");
    setPhase(current.phase);
    for (let attempt = 0; lease.current === current; ++attempt) {
      // An initial grant lookup or a delayed retry can finish after a switch
      // to another Space. Let the foreground handler revalidate the grant.
      if (selection === null && document.hidden) {
        current.expired = true;
        setPhase("recovering");
        return;
      }
      try {
        await remoteApi.startCameraUplink({ hostId, targetId, selection, request });
        if (lease.current !== current) {
          void remoteApi.updateCameraUplink(request, true).catch(() => {});
          return;
        }
        current.startedAt = performance.now();
        current.heartbeat.ready(current.startedAt);
        current.phase = "standby";
        if (selection) setSaved(old => old === null ? null : selection.remember);
        setPhase("standby");
        setOpen(false);
        if (!recovering) notify("started");
        return;
      } catch (error) {
        if (lease.current !== current) return;
        const delay = cameraArmDelay(error, attempt, selection === null);
        if (delay !== undefined) {
          await new Promise(resolve => window.setTimeout(resolve, delay));
          continue;
        }
        lease.current = null;
        setPhase("stopped");
        if (selection) setMessage(failure(error));
        else notify(failure(error));
        return;
      }
    }
  }, [hostId, targetId, notify]);

  useEffect(() => {
    const token = ++epoch.current;
    // Restoring a grant never enumerates cameras or prompts for camera access.
    let timer: number;
    const restore = (attempt: number) => {
      if (epoch.current !== token || lease.current) return;
      void remoteApi.cameraUplinkPreference(hostId, targetId).then(value => {
        if (epoch.current !== token || lease.current) return;
        setSaved(value);
        setRemember(Boolean(value));
        if (value) void arm(null);
      }).catch(() => {
        if (epoch.current === token && attempt < 4) {
          timer = window.setTimeout(() => restore(attempt + 1), 500 * 2 ** attempt);
        }
      });
    };
    timer = window.setTimeout(() => restore(0), 300);
    const hide = () => { release(); setPhase("stopped"); };
    window.addEventListener("pagehide", hide);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener("pagehide", hide);
      release();
    };
  }, [hostId, targetId, arm, release]);

  useEffect(() => {
    if (!armed) return;
    let canceled = false;
    const renew = async () => {
      const current = lease.current;
      if (!current) return;
      if (!current.expired) {
        const next = await current.heartbeat.poll(() => remoteApi.updateCameraUplink(current.request, false));
        if (canceled || lease.current !== current || !next || next === current.phase) return;
        if (next !== "stopped") {
          current.phase = next;
          setPhase(next);
          notify(next === "failed" ? "openFailed" : next === "standby" ? "released" : next);
          return;
        }
        current.expired = true;
        // Bound repeated registration failures even if start itself succeeded.
        shortLeases.current = performance.now() - current.startedAt < 6000 ? shortLeases.current + 1 : 0;
      }
      if (!current.remember || shortLeases.current > 2) {
        release();
        setPhase("stopped");
        notify("stopped");
        return;
      }
      // A suspended webview must reacquire the saved, verified grant. Never
      // replay a manual selection or register a new camera while hidden.
      setPhase("recovering");
      if (document.hidden) return;
      release();
      void arm(null, true);
    };
    const timer = window.setInterval(renew, 650);
    window.addEventListener("focus", renew);
    document.addEventListener("visibilitychange", renew);
    return () => {
      canceled = true;
      window.clearInterval(timer);
      window.removeEventListener("focus", renew);
      document.removeEventListener("visibilitychange", renew);
    };
  }, [armed, arm, release, notify]);

  async function forget() {
    const token = epoch.current;
    try {
      const result = await remoteApi.cameraUplinkPreference(hostId, targetId, true);
      if (result !== false) throw new Error("camera_preference");
      if (epoch.current !== token) return;
      setRemember(false);
      setSaved(false);
    } catch {
      if (epoch.current === token) notify("preferenceError");
    }
  }

  const stop = () => {
    release();
    setOpen(false);
    setPhase("stopped");
    notify("stopped");
    if (saved) void forget();
  };

  async function discover() {
    const token = ++epoch.current;
    const initial = !open;
    setOpen(true);
    setMessage("");
    setLoading(true);
    if (initial) {
      void remoteApi.cameraUplinkPreference(hostId, targetId).then(value => {
        if (epoch.current !== token) return;
        setSaved(value);
        setRemember(Boolean(value));
      }).catch(() => {});
    }
    try {
      const cameras = await remoteApi.listUplinkCameras();
      if (epoch.current !== token) return;
      setDevices(cameras);
      const preferred = cameras.find(d => d.id === deviceId) ?? cameras.find(d => d.iphone) ?? cameras[0];
      setDeviceId(preferred?.id ?? "");
      if (!preferred) setMessage("empty");
    } catch (error) {
      if (epoch.current !== token) return;
      setDevices([]);
      setDeviceId("");
      setMessage(failure(error));
    } finally {
      if (epoch.current === token) setLoading(false);
    }
  }

  const starting = phase === "starting";
  const capturing = phase === "live" || phase === "waking";
  const spinning = starting || phase === "waking" || phase === "recovering";
  const title = t(`cameraUplink.${armed ? phase : "title"}`) + (armed ? " · " + t(saved ? "cameraUplink.stopRemember" : "cameraUplink.stop") : "");
  const Icon = spinning ? LoaderCircle :
    phase === "failed" ? VideoOff : Video;
  const cancel = () => { release(); setOpen(false); setPhase("stopped"); };

  return (
    <>
      <Button variant={capturing ? "destructive" : "ghost"} size="icon-xs" type="button"
        className="kr-pro-icon-btn" title={title} aria-label={title} aria-pressed={armed}
        style={capturing ? { color: "white", background: "#bc253b" } :
          armed ? { color: phase === "failed" ? "#b77912" : "var(--accent-vivid)", background: "var(--accent-soft)" } : undefined}
        onClick={() => { if (armed) stop(); else { onOpen(); void discover(); } }}>
        {phase === "standby" ? <span className="relative inline-flex">
          <Video size={15} />
          <Clock3 aria-hidden="true" strokeWidth={2.5}
            style={{ position: "absolute", right: -3, bottom: -3, width: 10, height: 10, fill: "var(--bg-surface)" }} />
        </span> : <Icon size={15} className={spinning ? "animate-spin" : undefined} />}
      </Button>
      {open && <DecisionDialog
        title={t("cameraUplink.title")} icon={Video} busy={starting}
        description={t("cameraUplink.description", { host: host.host_name })}
        closeLabel={t("common.cancel")} onCancel={cancel}
        actions={<>
          <Button type="button" variant="outline" onClick={cancel}>{t("common.cancel")}</Button>
          <Button type="button" disabled={loading || starting || !deviceId}
            onClick={() => void arm({ deviceId, height: Number(height), remember })}>
            {t(starting ? "cameraUplink.starting" : "cameraUplink.start")}
          </Button>
        </>}>
        <div className="flex items-center gap-2">
          <KrSelect value={deviceId} onChange={setDeviceId} disabled={loading || starting || !devices.length}
            style={{ flex: 1, minWidth: 0 }} ariaLabel={t("cameraUplink.title")}
            placeholder={loading ? "…" : t("cameraUplink.title")}
            options={devices.map(d => ({ value: d.id, label: d.name }))} />
          <KrSelect value={height} onChange={setHeight} disabled={starting}
            ariaLabel={t("cameraUplink.quality")} style={{ width: 92 }}
            options={["720", "1080"].map(h => ({ value: h, label: h + "p" }))} />
          <Button type="button" variant="ghost" size="icon-sm" disabled={loading || starting}
            title={t("desk.refresh")} aria-label={t("desk.refresh")} onClick={() => void discover()}>
            <RefreshCw className={loading ? "animate-spin" : ""} size={15} />
          </Button>
        </div>
        {saved !== null && <div className="flex flex-wrap items-center justify-between gap-2">
          <label className="flex cursor-pointer items-center gap-2 text-sm">
            <Checkbox checked={remember} disabled={starting}
              onCheckedChange={value => setRemember(value === true)} />
            {t("cameraUplink.remember")}
          </label>
          {saved && <Button type="button" variant="ghost" size="sm" disabled={starting}
            onClick={() => void forget()}>{t("cameraUplink.forget")}</Button>}
        </div>}
        {message && <div className="text-sm text-destructive" role="alert">{t(`cameraUplink.${message}`)}</div>}
      </DecisionDialog>}
    </>
  );
}
