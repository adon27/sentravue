// PTZ page: pick a PTZ camera, see its video, and drive it. The controls
// themselves live in PtzControls, shared with the Live View dock.

import { Move } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { api } from "../services/api";
import { useApp } from "../services/store";
import { usePageActive, usePolling } from "../hooks";
import { VideoTile } from "../modules/video/VideoTile";
import { PtzControls } from "../components/PtzControls";
import { EmptyState, Notice, PageHeader, Select, Spinner } from "../components/ui";

export function PtzPage({ paused }: { paused: boolean }) {
  const focusChannel = useApp((s) => s.focusChannel);
  const pageActive = usePageActive();
  const tree = usePolling(() => api.cameraTree(), 15_000);
  const cameras = useMemo(() => (tree.data?.channels ?? []).filter((c) => c.ptz_capable && c.enabled), [tree.data]);
  const [channelId, setChannelId] = useState<number | null>(focusChannel);

  useEffect(() => {
    if (channelId === null && cameras.length > 0) setChannelId(cameras[0].id);
  }, [cameras, channelId]);

  const camera = cameras.find((c) => c.id === channelId) ?? null;

  if (tree.loading && !tree.data) return <Spinner label="Loading cameras" />;

  return (
    <>
      <PageHeader
        icon={<Move size={22} />}
        title="PTZ"
        actions={
          <Select aria-label="Camera" className="w-64" value={camera ? camera.id : ""} onChange={(e) => setChannelId(Number(e.target.value))} disabled={cameras.length === 0}>
            {cameras.length === 0 && <option value="">No PTZ cameras</option>}
            {cameras.length > 0 && !camera && (
              <option value="" disabled>
                Choose a PTZ camera
              </option>
            )}
            {cameras.map((c) => (
              <option key={c.id} value={c.id}>
                {c.name}
              </option>
            ))}
          </Select>
        }
      />
      {tree.error && !tree.data ? (
        <div className="p-5">
          <Notice tone="crit">The camera list could not be loaded: {tree.error}</Notice>
        </div>
      ) : cameras.length > 0 && !camera ? (
        // Opened for a camera without PTZ (or one no longer available).
        <EmptyState icon={<Move size={28} />} title="This camera has no PTZ">
          Choose a PTZ camera from the list at the top.
        </EmptyState>
      ) : cameras.length === 0 || !camera ? (
        <EmptyState icon={<Move size={28} />} title="No PTZ cameras available">
          A camera appears here when its device reports an ONVIF PTZ service and the camera's profile has a PTZ configuration. Use "Read channels from
          device" on the Devices page after enabling ONVIF on the camera.
        </EmptyState>
      ) : (
        <div className="flex min-h-0 flex-1">
          <div className="min-w-0 flex-1 bg-video p-px">
            <VideoTile key={camera.id} channelId={camera.id} profile="main" name={camera.name} active={!paused && pageActive} showInfo />
          </div>
          <aside className="w-80 shrink-0 overflow-auto border-l border-line bg-bg p-3" aria-label="PTZ controls">
            <PtzControls key={camera.id} channelId={camera.id} paused={paused} />
          </aside>
        </div>
      )}
    </>
  );
}
