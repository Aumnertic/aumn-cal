import { motion } from "motion/react";

interface Props {
  checked: boolean;
  onChange: () => void;
  label: string;
  tone?: string;
}

/** Round checkbox whose tick draws itself in. */
export function Checkbox({ checked, onChange, label, tone }: Props) {
  return (
    <button
      type="button"
      className="checkbox"
      data-checked={checked}
      aria-pressed={checked}
      aria-label={label}
      style={tone ? { "--tone": tone } as React.CSSProperties : undefined}
      onClick={(event) => { event.stopPropagation(); onChange(); }}
      onPointerDown={(event) => event.stopPropagation()}
    >
      <svg viewBox="0 0 18 18" aria-hidden="true">
        <motion.circle
          cx="9" cy="9" r="7.5"
          initial={false}
          animate={{ scale: checked ? [1, 1.18, 1] : 1 }}
          transition={{ duration: 0.28 }}
        />
        <motion.path
          d="M5.4 9.3 7.8 11.6 12.6 6.6"
          initial={false}
          animate={{ pathLength: checked ? 1 : 0, opacity: checked ? 1 : 0 }}
          transition={{ duration: 0.22, ease: "easeOut", delay: checked ? 0.06 : 0 }}
        />
      </svg>
    </button>
  );
}
