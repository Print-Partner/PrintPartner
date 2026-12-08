import { describe, expect, it } from "vitest";
import { jsonResponse, createEndpointTestHttp } from "../endpointTestHttp";
import { startPrinterUpload } from "./productionSend";

const http = createEndpointTestHttp();

describe("production send endpoints", () => {

  it("starts printer uploads and validates returned job ids", async () => {
    http.respond(jsonResponse({ job_id: " job-1 " }));

    await expect(
      startPrinterUpload({
        file: new File(["gcode"], "plate.gcode"),
        printer_id: "printer",
        start: false,
        profile_id: 7,
        unlabeled_names: ["unknown"],
      }),
    ).resolves.toBe("job-1");

    const form = http.requestForm();
    expect(http.calls[0]?.[0]).toContain("/jobs/printer-upload");
    expect(form.get("start")).toBe("0");
    expect(form.get("unlabeled_names")).toBe(JSON.stringify(["unknown"]));
  });

  it("surfaces upload errors", async () => {
    http.respond(jsonResponse({ detail: "No printer" }, 400));

    await expect(
      startPrinterUpload({
        file: new File(["gcode"], "plate.gcode"),
        printer_id: "missing",
      }),
    ).rejects.toThrow("No printer");
  });
});
