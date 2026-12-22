import type { SVGProps } from "react";

type IconProps = SVGProps<SVGSVGElement>;
type IconName = "repository" | "folder" | "file" | "arrowUpRight" | "arrowLeft" | "close" | "plus" | "branch" | "shield" | "terminal" | "key" | "chevronRight" | "arrowRight" | "book" | "inbox" | "search" | "grid" | "list" | "logout" | "download" | "copy" | "check";

export default function Icon({ name, ...props }: IconProps & { name: IconName }) {
  const paths: Record<IconName, React.ReactNode> = {
    repository: <><rect x="4" y="3" width="16" height="18" rx="2" /><path d="M8 3v18M11 8h5M11 12h5" /></>,
    folder: <path d="M3 7a2 2 0 0 1 2-2h5l2 2h7a2 2 0 0 1 2 2v10H3V7Z" />,
    file: <><path d="M6 3h8l4 4v14H6a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2Z" /><path d="M14 3v5h4M8 12h7M8 16h7" /></>,
    arrowUpRight: <path d="M5 19 19 5M8 5h11v11" />,
    arrowLeft: <path d="m12 19-7-7 7-7M5 12h14" />,
    arrowRight: <path d="m12 5 7 7-7 7M5 12h14" />,
    chevronRight: <path d="m9 5 7 7-7 7" />,
    close: <path d="M6 6 18 18M18 6 6 18" />,
    plus: <path d="M12 5v14M5 12h14" />,
    branch: <><circle cx="6" cy="5" r="2" /><circle cx="6" cy="19" r="2" /><circle cx="18" cy="5" r="2" /><path d="M6 7v10M18 7a8 8 0 0 1-8 8H6" /></>,
    shield: <><path d="m12 3 8 3v6c0 4-5 7-8 9-3-2-8-5-8-9V6l8-3Z" /><path d="m8 12 3 3 5-6" /></>,
    terminal: <><rect x="3" y="4" width="18" height="16" rx="3" /><path d="m7 9 3 3-3 3M13 15h4" /></>,
    key: <><circle cx="8" cy="9" r="5" /><path d="m12 13 7 7 3-3-2-2-2 2M5 8h.01" /></>,
    book: <><path d="M4 5a2 2 0 0 1 2-2h13v15H6a2 2 0 0 0-2 2V5Z" /><path d="M4 20a2 2 0 0 0 2 2h13v-4M9 7h6M9 11h4" /></>,
    inbox: <path d="M3 13l4-7h10l4 7v5a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1v-5Zm0 0h6l1 2h4l1-2h6" />,
    search: <><circle cx="10.5" cy="10.5" r="6.5" /><path d="m16 16 4 4" /></>,
    grid: <><rect x="3" y="3" width="7" height="7" rx="1" /><rect x="14" y="3" width="7" height="7" rx="1" /><rect x="3" y="14" width="7" height="7" rx="1" /><rect x="14" y="14" width="7" height="7" rx="1" /></>,
    list: <><path d="M9 5h12M9 12h12M9 19h12M3 5h1M3 12h1M3 19h1" /></>,
    logout: <><path d="M9 4H4v16h5M10 12h11m-4-4 4 4-4 4" /></>,
    download: <><path d="M12 3v12m0 0-4-4m4 4 4-4M4 17v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2" /></>,
    copy: <><rect x="9" y="9" width="11" height="11" rx="2" /><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" /></>,
    check: <path d="m5 12 5 5L20 7" />,
  };
  return <svg aria-hidden="true" focusable="false" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" {...props}>{paths[name]}</svg>;
}