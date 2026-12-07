import { useMemo, useState, type ReactNode } from "react";
import { AnimatePresence, motion } from "motion/react";
import { useCal, setState } from "../store";
import { actOnProposal, deleteTodo, openTodoEditor, quickAddTodo, toggleTodo } from "../actions";
import { dueDay, dueLabel, today } from "../time";
import type { Todo } from "../types";
import { Checkbox } from "./Checkbox";
import { Check, Close, Trash } from "./Icons";

const rowMotion = {
  layout: "position" as const,
  initial: { opacity: 0, y: -4 },
  animate: { opacity: 1, y: 0 },
  exit: { opacity: 0, height: 0, marginTop: 0, marginBottom: 0, transition: { duration: 0.18 } },
  transition: { type: "spring" as const, stiffness: 500, damping: 40 },
};

export function TodoRow({ todo, overdue }: { todo: Todo; overdue?: boolean }) {
  const done = todo.status === "done";
  const detail = dueLabel(todo);
  return (
    <motion.li {...rowMotion} className="todo-item">
      {/* Native HTML5 drag lives on a plain element: Motion's onDragStart is its own gesture API. */}
      <div
        className="todo-row"
        data-done={done}
        draggable={!done}
        title={done ? undefined : "拖到日历上排期"}
        onDragStart={(event) => {
          event.dataTransfer.setData("text/plain", todo.title);
          event.dataTransfer.effectAllowed = "move";
          setState({ draggingTodo: todo });
        }}
        onDragEnd={() => setState({ draggingTodo: null })}
      >
        <Checkbox checked={done} onChange={() => toggleTodo(todo)} label={done ? `重新打开 ${todo.title}` : `完成 ${todo.title}`} />
        <button type="button" className="todo-main" onClick={() => openTodoEditor(todo)}>
          <span className="todo-title">{todo.title}</span>
          {detail && <span className="todo-due" data-overdue={overdue && !done}>{detail}</span>}
        </button>
        <button type="button" className="row-delete" aria-label={`删除 ${todo.title}`} title="删除" onClick={() => deleteTodo(todo)}>
          <Trash />
        </button>
      </div>
    </motion.li>
  );
}

function ProposalTodo({ todo }: { todo: Todo }) {
  return (
    <motion.li {...rowMotion} className="todo-item">
      <div className="todo-row proposal">
        <span className="proposal-ring" aria-hidden="true" />
        <div className="todo-main static">
          <span className="todo-title">{todo.title}</span>
          <span className="todo-due">待确认{todo.due_date || todo.due_at_ms ? ` · ${dueLabel(todo)}` : ""}</span>
        </div>
        <div className="row-actions">
          <button type="button" className="mini-action" aria-label={`忽略 ${todo.title}`} title="忽略" onClick={() => actOnProposal("todo", todo, "dismiss")}><Close /></button>
          <button type="button" className="mini-action ok" aria-label={`确认 ${todo.title}`} title="确认" onClick={() => actOnProposal("todo", todo, "confirm")}><Check /></button>
        </div>
      </div>
    </motion.li>
  );
}

function Group({ title, count, tone, children }: { title: string; count: number; tone?: string; children: ReactNode }) {
  return (
    <motion.section layout="position" className="todo-group" data-tone={tone}>
      <h3>{title}<span>{count}</span></h3>
      <ul><AnimatePresence initial={false}>{children}</AnimatePresence></ul>
    </motion.section>
  );
}

export function TodoPanel() {
  const todos = useCal((s) => s.todos);
  const proposals = useCal((s) => s.todoProposals);
  const ready = useCal((s) => s.ready);
  const [title, setTitle] = useState("");
  const [busy, setBusy] = useState(false);
  const [showDone, setShowDone] = useState(false);

  const groups = useMemo(() => {
    const now = today();
    const open = todos.filter((t) => t.status === "todo");
    const byDue = (a: Todo, b: Todo) =>
      (a.due_at_ms ?? Date.parse(`${a.due_date}T23:59:00Z`)) - (b.due_at_ms ?? Date.parse(`${b.due_date}T23:59:00Z`));
    return {
      overdue: open.filter((t) => { const d = dueDay(t); return d && d < now; }).sort(byDue),
      today: open.filter((t) => dueDay(t) === now).sort(byDue),
      later: open.filter((t) => { const d = dueDay(t); return d && d > now; }).sort(byDue),
      anytime: open.filter((t) => !dueDay(t)).sort((a, b) => a.created_at_ms - b.created_at_ms),
      done: todos.filter((t) => t.status === "done").sort((a, b) => (b.completed_at_ms ?? 0) - (a.completed_at_ms ?? 0)).slice(0, 30),
    };
  }, [todos]);

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!title.trim() || busy) return;
    setBusy(true);
    if (await quickAddTodo(title)) setTitle("");
    setBusy(false);
  };

  const empty = ready && !proposals.length && !groups.overdue.length && !groups.today.length && !groups.later.length && !groups.anytime.length;

  return (
    <section className="todo-panel" aria-label="待办">
      <header className="panel-head">
        <h2>待办</h2>
      </header>
      <form className="quick-add" onSubmit={submit}>
        <span className="quick-ring" aria-hidden="true" />
        <input
          value={title}
          onChange={(e) => setTitle(e.target.value)}
          placeholder="添加待办，回车保存"
          aria-label="新待办标题"
          disabled={!ready || busy}
          autoComplete="off"
        />
      </form>
      <div className="todo-scroll">
        {proposals.length > 0 && (
          <Group title="待确认" count={proposals.length} tone="proposal">
            {proposals.map((todo) => <ProposalTodo key={todo.id} todo={todo} />)}
          </Group>
        )}
        {groups.overdue.length > 0 && (
          <Group title="已逾期" count={groups.overdue.length} tone="danger">
            {groups.overdue.map((todo) => <TodoRow key={todo.id} todo={todo} overdue />)}
          </Group>
        )}
        {groups.today.length > 0 && (
          <Group title="今天" count={groups.today.length}>
            {groups.today.map((todo) => <TodoRow key={todo.id} todo={todo} />)}
          </Group>
        )}
        {groups.later.length > 0 && (
          <Group title="之后" count={groups.later.length}>
            {groups.later.map((todo) => <TodoRow key={todo.id} todo={todo} />)}
          </Group>
        )}
        {groups.anytime.length > 0 && (
          <Group title="随时" count={groups.anytime.length}>
            {groups.anytime.map((todo) => <TodoRow key={todo.id} todo={todo} />)}
          </Group>
        )}
        {empty && <p className="panel-empty">全部完成，今天可以轻松一点。</p>}
        {groups.done.length > 0 && (
          <motion.section layout="position" className="todo-group done-group">
            <button type="button" className="group-toggle" aria-expanded={showDone} onClick={() => setShowDone((v) => !v)}>
              <motion.span animate={{ rotate: showDone ? 90 : 0 }} className="caret">›</motion.span>
              已完成<span>{groups.done.length}</span>
            </button>
            <AnimatePresence initial={false}>
              {showDone && (
                <motion.ul
                  initial={{ height: 0, opacity: 0 }}
                  animate={{ height: "auto", opacity: 1 }}
                  exit={{ height: 0, opacity: 0 }}
                  transition={{ duration: 0.2 }}
                >
                  <AnimatePresence initial={false}>
                    {groups.done.map((todo) => <TodoRow key={todo.id} todo={todo} />)}
                  </AnimatePresence>
                </motion.ul>
              )}
            </AnimatePresence>
          </motion.section>
        )}
      </div>
    </section>
  );
}
