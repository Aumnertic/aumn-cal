import { useEffect, useState } from "react";

/** Re-render on a wall-clock tick (default every 30s) so countdowns stay fresh. */
export function useNow(interval = 30_000) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), interval);
    return () => clearInterval(timer);
  }, [interval]);
  return now;
}
