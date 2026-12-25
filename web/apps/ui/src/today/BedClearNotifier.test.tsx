import type { CheckoffResultList } from "@print-partner/rust-client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, render, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { BedClearStatus } from "../frame/nativeDesktop";
import { installDesktop } from "../frame/nativeDesktop.test-utils";
import { BedClearNotifier } from "./BedClearNotifier";

type Result = CheckoffResultList["results"][number];

const result = (id: string, printerId: string, filename: string): Result => ({
  id,
  profile_id: 22,
  printer_id: printerId,
  integration_id: "sim-moonraker",
  filename,
  state: "awaiting_verify",
  host_outcome: "success",
  created_at: "2026-11-05T18:00:00.000Z",
  completed_at: "2026-11-05T19:00:00.000Z",
  applied_at: null,
  unit_count: 1,
  units: [{ part_id: 1, unit_index: 0, part_filename: `${filename}-part.stl` }],
  resolved_unit_count: 0,
  resolved_units: [],
});

const PRINTER = {
  model: "Voron 2.4",
  integration: { id: "sim-moonraker", kind: "moonraker", connection: "c0de" },
  state: { execution: "idle", bed_clear: "needs_clearing", display: "bed_to_clear" },
  ...{ reason: null, last_heard_at: null, progress_percent: null, loaded_filaments: [] },
};

const json = (body: unknown) =>
  new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

function start(status: BedClearStatus, results: Result[]) {
  const desktop = installDesktop(status);
  const core = { results };
  const fetchMock = vi.fn((path: string) =>
    Promise.resolve(
      path === "/api/v2/printer-checkoff"
        ? json({ results: core.results })
        : json({
            printers: [{ ...PRINTER, id: "p1", name: "Voron" }],
          }),
    ),
  );
  vi.stubGlobal("fetch", fetchMock);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <BedClearNotifier />
    </QueryClientProvider>,
  );
  const refetch = (next: Result[]) =>
    act(async () => {
      core.results = next;
      await client.refetchQueries({ queryKey: ["core", "checkoff"] });
    });
  return { desktop, fetchMock, refetch };
}

afterEach(() => {
  cleanup();
  delete window.__PRINT_PARTNER_NATIVE_DESKTOP__;
  vi.unstubAllGlobals();
});

describe("bed-clear notifications (GRE-2207)", () => {
  it("announces each new bed once, with only the result id and printer name", async () => {
    const waiting = result("r1", "p1", "dragon_head_v3");
    const { desktop, fetchMock, refetch } = start({ enabled: true, available: true }, [waiting]);
    await waitFor(() =>
      expect(fetchMock.mock.calls.some(([path]) => path === "/api/v2/printer-checkoff")).toBe(true),
    );
    await refetch([waiting]);
    expect(desktop.notifyBedClear).not.toHaveBeenCalled();

    const next = result("r2", "p1", "Plate 2 - Left Arm");
    await refetch([waiting, next]);
    await refetch([waiting, next]);
    await waitFor(() => expect(desktop.notifyBedClear).toHaveBeenCalledTimes(1));
    expect(desktop.notifyBedClear).toHaveBeenCalledWith({ event: "r2", printer: "Voron" });
    const sent = JSON.stringify(desktop.notifyBedClear.mock.calls);
    expect(sent).not.toMatch(/dragon|Left Arm|\.stl|gcode/);
  });

  it.each([
    { enabled: false, available: true },
    { enabled: true, available: false },
  ])("reads and announces nothing unless opted in and available (%o)", async (status) => {
    const { desktop, fetchMock } = start(status, [result("r1", "p1", "benchy")]);
    await waitFor(() => expect(desktop.bedClearNotifications).toHaveBeenCalled());
    await act(() => Promise.resolve());
    expect(fetchMock).not.toHaveBeenCalled();
    expect(desktop.notifyBedClear).not.toHaveBeenCalled();
  });
});
