import type { KeyboardEvent as ReactKeyboardEvent, PointerEvent as ReactPointerEvent } from "react";

type Props = {
  /** "x" resizes a width (a vertical edge), "y" a height (a horizontal edge). */
  axis: "x" | "y";
  value: number;
  min: number;
  max: number;
  reset: number;
  /** The size grows when the pointer moves this way: +1 right/down, -1 left/up. */
  grow: 1 | -1;
  label: string;
  controls?: string;
  className: string;
  onChange: (v: number) => void;
};

/** An edge you drag (or move with the arrow keys) to resize; Home or a double-click resets. */
export function Resizer({ axis, value, min, max, reset, grow, label, controls, className, onChange }: Props) {
  const clamp = (v: number) => Math.round(Math.min(max, Math.max(min, v)));
  const onPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    const el = e.currentTarget;
    const at = (ev: { clientX: number; clientY: number }) => (axis === "x" ? ev.clientX : ev.clientY);
    const start = at(e);
    const from = value;
    el.setPointerCapture(e.pointerId);
    document.documentElement.dataset.resizing = axis;
    const move = (ev: PointerEvent) => onChange(clamp(from + grow * (at(ev) - start)));
    const up = () => {
      delete document.documentElement.dataset.resizing;
      el.removeEventListener("pointermove", move);
      el.removeEventListener("pointerup", up);
      el.removeEventListener("pointercancel", up);
    };
    el.addEventListener("pointermove", move);
    el.addEventListener("pointerup", up);
    el.addEventListener("pointercancel", up);
  };
  const [less, more] = axis === "x" ? ["ArrowLeft", "ArrowRight"] : ["ArrowUp", "ArrowDown"];
  const onKeyDown = (e: ReactKeyboardEvent) => {
    const step = (e.shiftKey ? 40 : 10) * grow;
    if (e.key === less) onChange(clamp(value - step));
    else if (e.key === more) onChange(clamp(value + step));
    else if (e.key === "Home") onChange(clamp(reset));
    else return;
    e.preventDefault();
  };
  return (
    <div
      className={className}
      role="separator"
      aria-orientation={axis === "x" ? "vertical" : "horizontal"}
      aria-label={label}
      aria-controls={controls}
      aria-valuemin={min}
      aria-valuemax={max}
      aria-valuenow={value}
      tabIndex={0}
      title="Drag to resize. Double-click to reset."
      onPointerDown={onPointerDown}
      onDoubleClick={() => onChange(clamp(reset))}
      onKeyDown={onKeyDown}
    />
  );
}
