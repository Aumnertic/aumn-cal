import type { SVGProps } from "react";

const base = (props: SVGProps<SVGSVGElement>) => ({
  width: 16, height: 16, viewBox: "0 0 16 16", fill: "none", stroke: "currentColor",
  strokeWidth: 1.6, strokeLinecap: "round" as const, strokeLinejoin: "round" as const, "aria-hidden": true, ...props,
});

export const ChevronLeft = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="M10 3.5 5.5 8l4.5 4.5" /></svg>;
export const ChevronRight = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="M6 3.5 10.5 8 6 12.5" /></svg>;
export const Plus = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="M8 3v10M3 8h10" /></svg>;
export const Close = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="m4 4 8 8M12 4l-8 8" /></svg>;
export const Pin = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="M8 14s4.5-4 4.5-7.5a4.5 4.5 0 0 0-9 0C3.5 10 8 14 8 14Z" /><circle cx="8" cy="6.5" r="1.6" /></svg>;
export const Clock = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><circle cx="8" cy="8" r="5.8" /><path d="M8 4.8V8l2.2 1.4" /></svg>;
export const Note = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="M3.5 4h9M3.5 8h9M3.5 12h5.5" /></svg>;
export const Repeat = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="M11.5 2.5 13.5 4.5l-2 2" /><path d="M2.5 8V7a2.5 2.5 0 0 1 2.5-2.5h8.5" /><path d="M4.5 13.5 2.5 11.5l2-2" /><path d="M13.5 8v1a2.5 2.5 0 0 1-2.5 2.5H2.5" /></svg>;
export const Inbox = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="M2.5 9.5 4 3.5h8l1.5 6v3h-11v-3Z" /><path d="M2.5 9.5h3.2l.8 1.5h3l.8-1.5h3.2" /></svg>;
export const Check = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="m3.5 8.5 3 3 6-7" /></svg>;
export const Trash = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="M3 4.5h10M6.5 4.5V3h3v1.5M4.5 4.5l.6 8.5h5.8l.6-8.5" /></svg>;
export const Edit = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="M10.5 3 13 5.5 6 12.5H3.5V10L10.5 3Z" /></svg>;
export const Target = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><circle cx="8" cy="8" r="5.8" /><circle cx="8" cy="8" r="2.8" /><circle cx="8" cy="8" r="0.9" fill="currentColor" /></svg>;
export const Timeline = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="M4 3v10" /><circle cx="4" cy="4.5" r="1.4" fill="currentColor" /><circle cx="4" cy="11" r="1.4" /><path d="M7.5 4.5h5.5M7.5 8h4M7.5 11.5h5" /></svg>;
export const ArrowUpRight = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="M4.5 11.5 11.5 4.5M6 4.5h5.5V10" /></svg>;
export const Search = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><circle cx="7.2" cy="7.2" r="4.4" /><path d="m10.5 10.5 3 3" /></svg>;
export const Flag = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="M3.8 2.8v10.5M3.8 3.2h7.6l-1.6 2.6 1.6 2.6H3.8" /></svg>;
export const Pause = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="M6 4v8M10 4v8" /></svg>;
export const Reopen = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="M3 6.5V3h3.5" /><path d="M3.4 3.4A5.5 5.5 0 1 1 2.8 9" /></svg>;
export const Archive = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><rect x="2.3" y="3" width="11.4" height="2.8" rx="0.8" /><path d="M3.4 5.8v6.4a1 1 0 0 0 1 1h7.2a1 1 0 0 0 1-1V5.8M6.5 8.6h3" /></svg>;
export const LinkIcon = (p: SVGProps<SVGSVGElement>) => <svg {...base(p)}><path d="M6.8 9.2 9.2 6.8" /><path d="M5.6 11.8 4.4 13a2.4 2.4 0 0 1-3.4-3.4l1.6-1.6a2.4 2.4 0 0 1 3.4 0" transform="translate(1 -1)" /><path d="m9.4 4.2 1.2-1.2a2.4 2.4 0 0 1 3.4 3.4l-1.6 1.6a2.4 2.4 0 0 1-3.4 0" transform="translate(-0.6 0.6)" /></svg>;
