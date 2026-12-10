import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useId, useState } from "react";
import { bedClearStatusQuery, type NativeDesktop } from "../frame/nativeDesktop";

/**
 * The desktop's opt-in for bed-clear notifications (GRE-2207). Off until the owner turns it
 * on; the choice is saved by the desktop app, not the core.
 */
export function DesktopNotificationsSection({ desktop }: { desktop: NativeDesktop }) {
  const client = useQueryClient();
  const query = bedClearStatusQuery(desktop);
  const status = useQuery(query);
  const hintId = useId();
  const [failed, setFailed] = useState(false);
  const change = useMutation({
    retry: false,
    networkMode: "always",
    mutationFn: (enabled: boolean) => desktop.setBedClearNotifications(enabled),
    onSuccess: (next) => {
      client.setQueryData(query.queryKey, next);
      setFailed(false);
    },
    onError: () => setFailed(true),
  });
  if (status.isPending) return <p className="pp-muted">Reading the notification setting…</p>;
  if (status.isError) {
    return <p role="alert">The notification setting could not be read. Today still lists every bed to clear.</p>;
  }
  const { enabled, available } = status.data;
  return (
    <>
      <p id={hintId}>
        Off unless you turn it on. A notification names the printer only, never a file, plate or
        part. Today lists every bed to clear either way.
      </p>
      <label className="pp-setting">
        <input
          type="checkbox"
          checked={enabled}
          aria-describedby={hintId}
          disabled={change.isPending}
          onChange={(e) => change.mutate(e.target.checked)}
        />
        Notify me when a bed is ready to clear
      </label>
      {enabled && !available && (
        <p role="status">
          This computer did not accept notifications, so beds to clear show in Today only. Turn
          this off and on again to try once more.
        </p>
      )}
      {failed && (
        <p role="alert" className="pp-auth-problem">
          The choice was not saved. Try again.
        </p>
      )}
    </>
  );
}
