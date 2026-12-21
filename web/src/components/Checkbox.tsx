import { motion } from "motion/react";

interface Props {
  checked: boolean;
  onChange: () => void;
  label: string;
  tone?: string;
}

/** Concentric Liquid Glass checkbox with a single clean animated checkmark. */
export function Checkbox({ checked, onChange, label, tone }: Props) {
  return (
    <button
      type="button"
      className="checkbox"
      data-checked={checked}
      aria-pressed={checked}
      aria-label={label}
      style={tone ? ({ "--tone": tone } as React.CSSProperties) : undefined}
      onClick={(event) => { event.stopPropagation(); onChange(); }}
      onPointerDown={(event) => event.stopPropagation()}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true">
        <motion.path
          d="M3.5 8.4 6.6 11.4 12.5 4.8"
          initial={false}
          animate={{ pathLength: checked ? 1 : 0, opacity: checked ? 1 : 0 }}
          transition={{ duration: 0.2, ease: "easeOut" }}
        />
      </svg>
    </button>
  );
}
