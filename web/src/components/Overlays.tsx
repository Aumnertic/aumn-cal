import { useState } from "react";
import { AnimatePresence, motion } from "motion/react";
import { setState, useCal } from "../store";
import { connect } from "../actions";
import { ApiError } from "../api";

export function Toast() {
  const toast = useCal((s) => s.toast);
  return (
    <div className="toast-host" aria-live="polite">
      <AnimatePresence>
        {toast && (
          <motion.div
            key={toast.id}
            className="toast"
            initial={{ opacity: 0, y: 16, scale: 0.96 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 8, transition: { duration: 0.14 } }}
            transition={{ type: "spring", stiffness: 520, damping: 34 }}
          >
            {toast.message}
            {toast.undo && (
              <button type="button" onClick={() => { const undo = toast.undo!; setState({ toast: null }); undo(); }}>撤回</button>
            )}
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
}

export function ConnectGate() {
  const token = useCal((s) => s.token);
  const notice = useCal((s) => s.notice);
  const [value, setValue] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!value.trim() || busy) return;
    setBusy(true);
    setError("");
    try {
      await connect(value.trim());
      setValue("");
    } catch (err) {
      setError(err instanceof ApiError && (err.status === 401 || err.status === 403) ? "访问令牌无效。" : "暂时无法连接 Cal。");
    } finally {
      setBusy(false);
    }
  };

  return (
    <AnimatePresence>
      {!token && (
        <motion.div className="gate" initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0, transition: { duration: 0.25 } }}>
          <motion.form
            className="gate-card"
            onSubmit={submit}
            initial={{ opacity: 0, y: 16, scale: 0.98 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: -12, scale: 0.98 }}
            transition={{ type: "spring", stiffness: 380, damping: 32 }}
          >
            <img src="/cal-mark.svg" width="44" height="44" alt="" />
            <h1>连接 Cal</h1>
            <p>输入访问令牌。令牌只保存在当前页面内存中。</p>
            <input
              type="password"
              autoFocus
              autoComplete="off"
              spellCheck={false}
              value={value}
              onChange={(e) => setValue(e.target.value)}
              placeholder="访问令牌"
              aria-label="访问令牌"
            />
            {(error || notice) && <p className="form-error" role="alert">{error || notice}</p>}
            <button type="submit" className="btn primary block" disabled={busy || !value.trim()}>{busy ? "连接中…" : "连接"}</button>
          </motion.form>
        </motion.div>
      )}
    </AnimatePresence>
  );
}
