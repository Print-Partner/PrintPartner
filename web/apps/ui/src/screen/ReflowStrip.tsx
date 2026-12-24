import type { ReflowResult, ScheduleView } from "@print-partner/rust-client";
import { useId, type CSSProperties } from "react";
import { durationText, kindWords } from "./plate";

type Move = Extract<ReflowResult, { mode: "preview" }>["moves"][number];
type Bar = { id: string; label: string; seconds: number | null; isNew: boolean };

/** The plates each target printer will hold, in queue order: the core puts moved ones last. */
function targetBars(moves: readonly Move[], { printers }: ScheduleView) {
  const moved = new Set(moves.map((move) => move.item_id));
  // Queue IDs are unique in the Schedule. Other blocks' are so only on their own printer.
  const times = new Map(
    printers.flatMap(({ blocks }) =>
      blocks.map((block) => [block.id, block.estimated_duration_seconds || null]),
    ),
  );
  return [...new Set(moves.map((move) => move.to_printer_id))].map((id) => {
    const printer = printers.find(({ printer_id }) => printer_id === id);
    // The schedule is read after the preview, so it can hold a moved plate here already.
    const held = (printer?.blocks ?? []).filter((block) => !moved.has(block.id));
    const bars: Bar[] = held.map((block) => ({
      id: block.id,
      label: [printer && kindWords(printer, block), block.filename].filter(Boolean).join(" · "),
      seconds: block.estimated_duration_seconds || null,
      isNew: false,
    }));
    for (const { item_id, to_printer_id, filename } of moves) {
      if (to_printer_id !== id) continue;
      const seconds = times.get(item_id) ?? null;
      bars.push({ id: item_id, label: `New · ${filename}`, seconds, isNew: true });
    }
    return { id, bars };
  });
}

/**
 * Each target printer's plates after Reflow, with the new ones marked and a line below or beside
 * each on one time scale. The line is apart from the text, whose length would change it.
 */
export function ReflowStrip({
  moves,
  schedule,
  nameOf,
}: {
  moves: readonly Move[];
  schedule: ScheduleView;
  nameOf: (printerId: string) => string;
}) {
  const heading = useId();
  const targets = targetBars(moves, schedule);
  const longest = Math.max(
    1,
    ...targets.flatMap(({ bars }) => bars.map(({ seconds }) => seconds ?? 0)),
  );
  const length = (seconds: number | null) =>
    ({ "--pp-bar": `${((seconds ?? 0) / longest) * 100}%` }) as CSSProperties;
  return (
    <section aria-labelledby={heading}>
      <h3 id={heading}>Target printers after Reflow</h3>
      <p className="pp-muted">
        Plates are in queue order, with the new ones last. A longer line is a longer print, on one
        scale for every printer.
      </p>
      <dl className="pp-reflow-strip">
        {targets.map(({ id, bars }) => (
          <div key={id}>
            <dt>{nameOf(id)}</dt>
            <dd>
              <ol>
                {bars.map(({ id: plate, label, seconds, isNew }) => (
                  <li key={plate} data-new={isNew || undefined} style={length(seconds)}>
                    <span>{label}</span>
                    <span className="num">
                      {seconds === null ? "Time not recorded" : durationText(seconds)}
                    </span>
                  </li>
                ))}
              </ol>
            </dd>
          </div>
        ))}
      </dl>
    </section>
  );
}
