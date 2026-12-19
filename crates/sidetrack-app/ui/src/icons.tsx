// Sidebar icons: 16px, 1.5px stroke, round joins, drawn in currentColor.
import type { ReactNode } from "react";

const Svg = ({ children }: { children: ReactNode }) => (
  <svg className="icon" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
    {children}
  </svg>
);

export const PlusIcon = () => (
  <Svg>
    <path d="M8 3v10M3 8h10" />
  </Svg>
);

export const SettingsIcon = () => (
  <Svg>
    <circle cx="8" cy="8" r="2" />
    <path d="M8 1.75v1.5M8 12.75v1.5M1.75 8h1.5M12.75 8h1.5M3.58 3.58l1.06 1.06M11.36 11.36l1.06 1.06M3.58 12.42l1.06-1.06M11.36 4.64l1.06-1.06" />
  </Svg>
);

export const BranchIcon = () => (
  <Svg>
    <circle cx="4.5" cy="3.5" r="1.5" />
    <circle cx="4.5" cy="12.5" r="1.5" />
    <circle cx="11.5" cy="5" r="1.5" />
    <path d="M4.5 5v6M11.5 6.5c0 2.5-3 2.5-6 4.5" />
  </Svg>
);

export const DatabaseIcon = () => (
  <Svg>
    <ellipse cx="8" cy="3.75" rx="5" ry="1.75" />
    <path d="M3 3.75v8.5c0 .97 2.24 1.75 5 1.75s5-.78 5-1.75v-8.5M3 8c0 .97 2.24 1.75 5 1.75S13 8.97 13 8" />
  </Svg>
);

export const ContainerIcon = () => (
  <Svg>
    <path d="M8 1.75 13.5 4.5v7L8 14.25 2.5 11.5v-7L8 1.75Z" />
    <path d="M2.5 4.5 8 7.25l5.5-2.75M8 7.25v7" />
  </Svg>
);

export const StructureIcon = () => (
  <Svg>
    <rect x="5.75" y="1.75" width="4.5" height="3.5" rx="1" />
    <rect x="1.75" y="10.75" width="4.5" height="3.5" rx="1" />
    <rect x="9.75" y="10.75" width="4.5" height="3.5" rx="1" />
    <path d="M8 5.25V8M4 10.75V8h8v2.75" />
  </Svg>
);
