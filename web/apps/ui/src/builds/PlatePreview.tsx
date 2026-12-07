import { useId } from "react";
import type { ManagedPlate, ManagedPlateUnit } from "./managedPlates";

const HEX_COLOR = /^#[0-9a-fA-F]{6}$/;

/** Formats micrometres in millimetres with at most one decimal place and no trailing `.0`. */
export function formatMm(um: number): string {
  const mm = um / 1000;
  const fixed = Number.isInteger(mm) ? String(mm) : mm.toFixed(1).replace(/\.0$/, "");
  return fixed;
}

function validHexColor(value: string | undefined): string | null {
  return value && HEX_COLOR.test(value) ? value : null;
}

function unitLabel(unit: ManagedPlateUnit, index: number): string {
  return unit.filename || unit.object_name || unit.token || `Unit ${index + 1}`;
}

type PlacedUnitGeometry = ManagedPlateUnit & {
  x_um: number;
  y_um: number;
  width_um: number;
  depth_um: number;
};

function hasUnitGeometry(unit: ManagedPlateUnit): unit is PlacedUnitGeometry {
  return (
    unit.x_um !== undefined &&
    unit.y_um !== undefined &&
    unit.width_um !== undefined &&
    unit.depth_um !== undefined &&
    unit.width_um > 0 &&
    unit.depth_um > 0
  );
}

function shortSvgLabel(label: string, widthUm: number, bedWidthUm: number, index: number): string {
  const ratio = widthUm / bedWidthUm;
  if (ratio < 0.14) return `${index + 1}`;
  const maxChars = Math.max(4, Math.min(20, Math.floor(ratio * 42)));
  return label.length > maxChars ? `${label.slice(0, maxChars - 1)}…` : label;
}

function unitDescription(unit: ManagedPlateUnit, index: number): string {
  const name = unitLabel(unit, index);
  const parts: string[] = [name];
  if (hasUnitGeometry(unit)) {
    const dims =
      unit.height_um !== undefined
        ? `${formatMm(unit.width_um)} × ${formatMm(unit.depth_um)} × ${formatMm(unit.height_um)} mm`
        : `${formatMm(unit.width_um)} × ${formatMm(unit.depth_um)} mm`;
    parts.push(`${dims} at (${formatMm(unit.x_um)}, ${formatMm(unit.y_um)}) mm`);
  }
  if (unit.pinned) parts.push("pinned");
  if (unit.completed) parts.push("printed");
  return parts.join(" — ");
}

/**
 * Non-WebGL inline SVG bed preview of an accepted managed Plate, paired with a
 * structured text equivalent. Renders without `<canvas>`, WebGL, or Three.js.
 */
export function PlatePreview({ plate }: { plate: ManagedPlate }) {
  const baseId = useId();
  const captionId = `${baseId}-caption`;
  const summaryId = `${baseId}-summary`;
  const gridPatternId = `${baseId}-grid`;

  const bedWidthUm = plate.printer.bed_width_um;
  const bedDepthUm = plate.printer.bed_depth_um;
  const marginUm = plate.printer.margin_um ?? 0;
  const hasBed =
    bedWidthUm !== undefined && bedDepthUm !== undefined && bedWidthUm > 0 && bedDepthUm > 0;
  const unitCountLabel = `${plate.units.length} ${plate.units.length === 1 ? "unit" : "units"}`;
  const bedSummary = hasBed
    ? `${formatMm(bedWidthUm)} × ${formatMm(bedDepthUm)} mm bed${
        marginUm > 0 ? `, ${formatMm(marginUm)} mm margin` : ""
      }`
    : null;
  const svgDescription =
    plate.units.length === 0
      ? `Empty bed for Plate ${plate.ordinal} on ${plate.printer.name}${
          bedSummary ? ` (${bedSummary})` : ""
        }.`
      : `Plate ${plate.ordinal} on ${plate.printer.name}${
          bedSummary ? ` (${bedSummary})` : ""
        } with ${unitCountLabel}: ${plate.units
          .map((unit, index) => unitDescription(unit, index))
          .join("; ")}.`;

  const placedUnits = plate.units.filter(hasUnitGeometry);
  const strokeWidth = hasBed
    ? Math.max(500, Math.round(Math.max(bedWidthUm, bedDepthUm) / 360))
    : 500;
  const cornerRadius = hasBed
    ? Math.max(1000, Math.round(Math.min(bedWidthUm, bedDepthUm) / 90))
    : 1000;
  const showMargin =
    hasBed && marginUm > 0 && marginUm * 2 < bedWidthUm && marginUm * 2 < bedDepthUm;

  return (
    <figure className="pp-plate-preview" data-plate-preview={plate.plate_id}>
      <figcaption id={captionId} className="pp-plate-preview-caption">
        <span>
          Plate <span className="num">{plate.ordinal}</span> bed preview
        </span>
        {bedSummary && (
          <span className="pp-muted">
            {" "}
            (<span className="num">{bedSummary}</span>)
          </span>
        )}
      </figcaption>

      {hasBed && (
        <svg
          className="pp-plate-preview-svg"
          role="img"
          aria-labelledby={captionId}
          aria-describedby={summaryId}
          viewBox={`0 0 ${bedWidthUm} ${bedDepthUm}`}
          preserveAspectRatio="xMidYMid meet"
        >
          <title>
            Plate {plate.ordinal} layout on {plate.printer.name}
          </title>
          <desc>{svgDescription}</desc>
          <defs>
            <pattern id={gridPatternId} width="10000" height="10000" patternUnits="userSpaceOnUse">
              <path
                d="M 10000 0 L 0 0 0 10000"
                fill="none"
                className="pp-plate-preview-grid-line"
                strokeWidth={Math.max(250, Math.round(strokeWidth * 0.6))}
              />
            </pattern>
          </defs>
          <rect
            x="0"
            y="0"
            width={bedWidthUm}
            height={bedDepthUm}
            className="pp-plate-preview-bed"
          />
          <rect
            x="0"
            y="0"
            width={bedWidthUm}
            height={bedDepthUm}
            fill={`url(#${gridPatternId})`}
          />
          {showMargin && (
            <rect
              x={marginUm}
              y={marginUm}
              width={bedWidthUm - marginUm * 2}
              height={bedDepthUm - marginUm * 2}
              fill="none"
              className="pp-plate-preview-margin"
              strokeWidth={strokeWidth}
              strokeDasharray={`${strokeWidth * 4} ${strokeWidth * 3}`}
            />
          )}
          {placedUnits.map((unit, index) => {
            const label = unitLabel(unit, index);
            const hex = validHexColor(unit.filament_hex);
            const fontSize = Math.max(
              3200,
              Math.min(7200, Math.round(Math.min(unit.width_um / 6, unit.depth_um * 0.45))),
            );
            const swatchRadius = Math.max(
              1500,
              Math.min(3500, Math.round(Math.min(unit.width_um, unit.depth_um) * 0.14)),
            );
            const showSwatch =
              hex !== null &&
              unit.width_um >= swatchRadius * 4 &&
              unit.depth_um >= swatchRadius * 4;
            return (
              <g key={unit.token} data-unit-token={unit.token}>
                <title>{unitDescription(unit, index)}</title>
                <rect
                  x={unit.x_um}
                  y={unit.y_um}
                  width={unit.width_um}
                  height={unit.depth_um}
                  rx={Math.min(
                    cornerRadius,
                    Math.round(Math.min(unit.width_um, unit.depth_um) / 4),
                  )}
                  className="pp-plate-preview-unit"
                  strokeWidth={strokeWidth}
                  data-pinned={unit.pinned ? "true" : undefined}
                  data-completed={unit.completed ? "true" : undefined}
                />
                {showSwatch && (
                  <circle
                    cx={unit.x_um + swatchRadius * 1.8}
                    cy={unit.y_um + swatchRadius * 1.8}
                    r={swatchRadius}
                    fill={hex}
                    className="pp-plate-preview-swatch"
                    strokeWidth={Math.max(300, Math.round(strokeWidth * 0.75))}
                  />
                )}
                <text
                  x={unit.x_um + unit.width_um / 2}
                  y={unit.y_um + unit.depth_um / 2}
                  textAnchor="middle"
                  dominantBaseline="middle"
                  fontSize={fontSize}
                  className="pp-plate-preview-label"
                >
                  {shortSvgLabel(label, unit.width_um, bedWidthUm, index)}
                </text>
              </g>
            );
          })}
        </svg>
      )}

      <div id={summaryId} className="pp-plate-preview-text">
        {plate.units.length === 0 ? (
          <p className="pp-muted">No units placed on Plate {plate.ordinal}.</p>
        ) : (
          <ol className="pp-plate-preview-units" aria-label={`Plate ${plate.ordinal} units`}>
            {plate.units.map((unit, index) => {
              const name = unitLabel(unit, index);
              return (
                <li key={unit.token} className="pp-plate-preview-unit-row">
                  <span className="pp-plate-preview-unit-name">{name}</span>
                  {hasUnitGeometry(unit) && (
                    <span className="pp-muted">
                      {" "}
                      <span className="num">
                        {formatMm(unit.width_um)} × {formatMm(unit.depth_um)}
                        {unit.height_um !== undefined ? ` × ${formatMm(unit.height_um)}` : ""} mm
                      </span>{" "}
                      at (
                      <span className="num">
                        {formatMm(unit.x_um)}, {formatMm(unit.y_um)}
                      </span>
                      ) mm
                    </span>
                  )}
                  {unit.pinned && <span className="pp-muted"> · pinned</span>}
                  {unit.completed && <span className="pp-muted"> · printed</span>}
                </li>
              );
            })}
          </ol>
        )}
      </div>
    </figure>
  );
}
