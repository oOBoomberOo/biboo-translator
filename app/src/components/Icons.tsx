// Single-weight line glyphs, drawn to match docs/mockup/index.html.
import type { SVGProps } from "react";

type P = SVGProps<SVGSVGElement>;
const base = (size: number, p: P): P => ({ width: size, height: size, "aria-hidden": true, focusable: false, ...p });

export const HomeIcon = (p: P) => (
  <svg viewBox="0 0 16 16" {...base(16, p)}>
    <path
      d="M2.5 7.2 8 2.5l5.5 4.7v6.3h-3.8V9.8H6.3v3.7H2.5z"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.2"
      strokeLinejoin="round"
    />
  </svg>
);

export const SeriesIcon = (p: P) => (
  <svg viewBox="0 0 16 16" {...base(16, p)}>
    <g fill="none" stroke="currentColor" strokeWidth="1.2">
      <rect x="2" y="2.5" width="3.5" height="4.5" rx=".5" />
      <rect x="2" y="9" width="3.5" height="4.5" rx=".5" />
      <path d="M7.5 4h6.5M7.5 6h4M7.5 10.5h6.5M7.5 12.5h4" />
    </g>
  </svg>
);

export const SettingsIcon = (p: P) => (
  <svg viewBox="0 0 16 16" {...base(16, p)}>
    <g fill="none" stroke="currentColor" strokeWidth="1.2">
      <path d="M2 4h12M2 8h12M2 12h12" />
      <circle cx="10.5" cy="4" r="1.6" fill="var(--nav-bg)" />
      <circle cx="5.5" cy="8" r="1.6" fill="var(--nav-bg)" />
      <circle cx="9" cy="12" r="1.6" fill="var(--nav-bg)" />
    </g>
  </svg>
);

export const ChevronIcon = (p: P) => (
  <svg viewBox="0 0 12 12" {...base(12, p)}>
    <path d="M2.5 4.5 6 8l3.5-3.5" fill="none" stroke="currentColor" strokeWidth="1.2" />
  </svg>
);

export const CheckMark = (p: P) => (
  <svg viewBox="0 0 20 20" {...base(20, p)}>
    <circle cx="10" cy="10" r="9" fill="currentColor" />
    <path d="M6 10.2l2.7 2.7L14.2 7.4" fill="none" stroke="#fff" strokeWidth="1.6" />
  </svg>
);

export const DoingMark = (p: P) => (
  <svg viewBox="0 0 20 20" {...base(20, p)}>
    <circle cx="10" cy="10" r="8.4" fill="none" stroke="currentColor" strokeWidth="1.4" />
    <path d="M10 4a6 6 0 0 1 0 12z" fill="currentColor" />
  </svg>
);

export const TodoMark = (p: P) => (
  <svg viewBox="0 0 20 20" {...base(20, p)}>
    <circle cx="10" cy="10" r="8.4" fill="none" stroke="currentColor" strokeWidth="1.4" />
  </svg>
);

export const WarnMark = (p: P) => (
  <svg viewBox="0 0 20 20" {...base(20, p)}>
    <circle cx="10" cy="10" r="9" fill="currentColor" />
    <path d="M10 5.5v5.5M10 13.2v1.4" stroke="#fff" strokeWidth="1.7" />
  </svg>
);
