import { AnimatePresence, motion } from "motion/react";
import { setState, useCal } from "../store";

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

export function AccessGate() {
  const authenticated = useCal((s) => s.authenticated);
  const authChecked = useCal((s) => s.authChecked);
  const notice = useCal((s) => s.notice);
  const reloginUrl = useCal((s) => s.reloginUrl);

  return (
    <AnimatePresence>
      {authChecked && !authenticated && (
        <motion.div className="gate" initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0, transition: { duration: 0.25 } }}>
          <motion.div
            className="gate-card"
            initial={{ opacity: 0, y: 16, scale: 0.98 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: -12, scale: 0.98 }}
            transition={{ type: "spring", stiffness: 380, damping: 32 }}
          >
            <span className="gate-mark">
              <img src="/cal-mark.svg" width="28" height="28" alt="" />
            </span>
            <h1>连接 Cal</h1>
            <p>{notice || "使用 Cloudflare Access 验证授权邮箱后进入。"}</p>
            <a href={reloginUrl} className="btn primary block">使用 Cloudflare Access 登录</a>
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>
  );
}
