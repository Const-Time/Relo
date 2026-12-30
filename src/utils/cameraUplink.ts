import type { remoteApi } from "../api/remote";

export interface CameraDesktop {
  hostId: string;
  targetId: string;
}

type CameraStatus = Awaited<ReturnType<typeof remoteApi.updateCameraUplink>>;

// Native owns the six-second lease. Losing an IPC reply is inconclusive, and
// "stopped" from a call made before registration must not cancel a new start.
export class CameraHeartbeat {
  private pending?: { at: number };
  private confirmedAt?: number;

  ready(now = performance.now()) {
    this.pending = undefined;
    this.confirmedAt = now;
  }

  async poll(read: () => Promise<CameraStatus>, now = performance.now()): Promise<CameraStatus | null> {
    if (this.pending && now - this.pending.at < 2000) return null;
    const call = { at: now };
    this.pending = call;
    const next = await read().catch(() => null);
    if (this.pending !== call) return null;
    this.pending = undefined;
    if (this.confirmedAt === undefined) return null;
    if (!next) return now - this.confirmedAt >= 6000 ? "recovering" : null;
    this.confirmedAt = now;
    return next;
  }
}

// Only the desktop which owns the camera may keep its existing subscription.
// Rendering, input, clipboard and other background work still follow visibility.
export function keepHiddenCameraSubscription(
  owner: CameraDesktop | null,
  active: {
    hostId: string | null;
    targetId: string | null;
    hidden: boolean;
    inStage: boolean;
    connected: boolean;
    controlAllowed: boolean;
  }
): boolean {
  return Boolean(
    owner && active.hidden && active.inStage && active.connected && active.controlAllowed &&
    owner.hostId === active.hostId && owner.targetId === active.targetId
  );
}

// A restored grant can race the foreground desktop subscription and the last
// stop reply. Never retry a denied grant, another active owner or a missing key.
export function cameraArmDelay(error: unknown, attempt: number, restoring: boolean): number | undefined {
  const reason = String(error);
  if (reason.includes("camera_busy_reconnect")) {
    return [250, 500, 1000, 1500, 1500, 1750][attempt];
  }
  if (reason.includes("camera_requires_encrypted_desktop")) {
    return restoring ? [250, 500, 1000, 2000, 3000, 5000][attempt] : [500, 500, 500, 500][attempt];
  }
  if (restoring && (reason.includes("camera_releasing") || reason.includes("camera_stopped") ||
      /is not connected|disconnected|timed out|timeout/i.test(reason))) {
    return [500, 1000, 2000, 4000, 8000][attempt];
  }
  return undefined;
}
