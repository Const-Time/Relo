import { cameraArmDelay, CameraHeartbeat, keepHiddenCameraSubscription } from "./cameraUplink.ts";

const NODE_TEST: string = "node:test";
const NODE_ASSERT: string = "node:assert/strict";
const { test }: { test(name: string, run: () => void | Promise<void>): void } = await import(NODE_TEST);
const assert: { equal(actual: unknown, expected: unknown): void } = await import(NODE_ASSERT);

test("a missing renewal reply does not stop sharing or block the next renewal", async () => {
  const heartbeat = new CameraHeartbeat();
  heartbeat.ready(0);
  const fail = async (): Promise<never> => { throw new Error("IPC unavailable"); };
  assert.equal(await heartbeat.poll(fail, 650), null);
  assert.equal(await heartbeat.poll(async () => "live", 1300), "live");
  assert.equal(await heartbeat.poll(fail, 7400), "recovering");
  assert.equal(await heartbeat.poll(async () => "standby", 8050), "standby");
});

test("a late stop reply from a pending start or superseded poll is ignored", async () => {
  const heartbeat = new CameraHeartbeat();
  let reply!: (status: "stopped") => void;
  const delay = () => new Promise<"stopped">(resolve => { reply = resolve; });
  const early = heartbeat.poll(delay, 0);
  heartbeat.ready(100);
  reply("stopped");
  assert.equal(await early, null);
  const late = heartbeat.poll(delay, 650);
  assert.equal(await heartbeat.poll(async () => "stopped", 1300), null);
  assert.equal(await heartbeat.poll(async () => "live", 3000), "live");
  reply("stopped");
  assert.equal(await late, null);
  assert.equal(await heartbeat.poll(async () => "stopped", 3650), "stopped");
});

test("only the authorized desktop keeps its subscription while switching Spaces", () => {
  const owner = { hostId: "host", targetId: "desktop" };
  const active = { ...owner, connected: true, controlAllowed: true, hidden: true, inStage: true };
  assert.equal(keepHiddenCameraSubscription(owner, active), true);
  assert.equal(keepHiddenCameraSubscription(null, active), false);
  for (const change of [
    { hostId: "other" }, { targetId: "other" }, { targetId: null },
    { connected: false }, { controlAllowed: false }, { inStage: false }, { hidden: false },
  ]) {
    assert.equal(keepHiddenCameraSubscription(owner, { ...active, ...change }), false);
  }
});

test("restoring a saved grant tolerates a delayed subscription and stops retrying", () => {
  for (const cause of [
    "camera_busy_reconnect", "camera_requires_encrypted_desktop", "camera_releasing",
    "camera_stopped", "remote peer disconnected", "host 'local' is not connected", "RPC timed out",
  ]) {
    assert.equal(typeof cameraArmDelay(new Error(cause), 0, true), "number");
    assert.equal(cameraArmDelay(cause, 7, true), undefined);
  }
  assert.equal(cameraArmDelay("camera_stopped", 0, false), undefined);
  assert.equal(cameraArmDelay("disconnected", 0, false), undefined);
});

test("denied, revoked and competing leases cannot trigger an automatic retry", () => {
  for (const cause of [
    "camera_disabled", "camera_busy_local", "camera_busy_remote", "camera_permission",
    "camera_preference", "camera_invalid", "unsupported_extension",
  ]) {
    assert.equal(cameraArmDelay(new Error(cause), 0, true), undefined);
    assert.equal(cameraArmDelay(new Error(cause), 0, false), undefined);
  }
});
