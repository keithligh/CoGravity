/**
 * CoGravity Desktop Dashboard — crisp, mouse-first Windows utility for managing
 * parallel isolated Google Antigravity 2.0 Spaces.
 *
 * Keeps the user's Primary Antigravity 2.0 install untouched, previews each Space's
 * color-badged Desktop shortcut icon, consolidates Space maintenance into a clean
 * overflow menu, and pins modal headers/footers cleanly down to 520x540.
 */
import {
  useEffect,
  useRef,
  useState,
  type CSSProperties,
  type FormEvent,
  type MouseEvent as ReactMouseEvent,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import {
  CURRENT_TERMS_VERSION,
  DEFAULT_UI_LANGUAGE,
  LANGUAGE_OPTIONS,
  MESSAGES,
  TERMS_ACCEPTED_STORAGE_KEY,
  UI_LANGUAGE_STORAGE_KEY,
  localizeBackendError,
  normalizeUiLanguage,
  type UiLanguage,
} from "./i18n";

interface SpaceThemePreset {
  id: string;
  label: string;
  badgeColor: string;
  hubSurfaceColor: string;
}

interface MainAccountView {
  email: string | null;
  signedIn: boolean;
  running: boolean;
}

interface DetectedAccount {
  email: string | null;
  signedIn: boolean;
  tokenExpired: boolean;
}

interface SpaceView {
  id: string;
  name: string;
  themeId: string;
  badgeColor: string;
  hubSurfaceColor: string;
  shareSkillsAndPlugins: boolean;
  hasDesktopShortcut: boolean;
  shortcutName: string;
  running: boolean;
  pid: number | null;
  ramMb: number | null;
  processCount: number | null;
  account: DetectedAccount;
  duplicateAccountOf: string | null;
  sandboxPath: string;
}

interface DashboardState {
  appVersion: string;
  portableMode: boolean;
  uiLanguage?: string;
  termsAccepted: boolean;
  termsVersion: number;
  antigravityFound: boolean;
  antigravityPath: string | null;
  spacesRoot: string;
  mainAccount: MainAccountView;
  themes: SpaceThemePreset[];
  spaces: SpaceView[];
  lastLaunchError: string | null;
}

type BusyKind =
  | "launch"
  | "focus"
  | "stop"
  | "shortcut"
  | "repair"
  | "switch"
  | "close-switch"
  | "delete"
  | "close-delete"
  | "create-only"
  | "create-launch"
  | "save";

interface BusyAction {
  id: string;
  kind: BusyKind;
}

const DEFAULT_THEMES: SpaceThemePreset[] = [
  { id: "indigo", label: "Nebula Indigo", badgeColor: "#6366f1", hubSurfaceColor: "#0b0d1a" },
  { id: "emerald", label: "Aurora Emerald", badgeColor: "#10b981", hubSurfaceColor: "#071410" },
  { id: "amber", label: "Solar Amber", badgeColor: "#f59e0b", hubSurfaceColor: "#161007" },
  { id: "rose", label: "Nova Rose", badgeColor: "#ec4899", hubSurfaceColor: "#160911" },
  { id: "cyan", label: "Glacier Cyan", badgeColor: "#06b6d4", hubSurfaceColor: "#071318" },
  { id: "obsidian", label: "Pure Obsidian", badgeColor: "#94a3b8", hubSurfaceColor: "#070708" },
];

/** Browser-preview & hover-tooltip mirror of canonical `cogravity_core::CREATOR_LINKEDIN_URL`. */
const CREATOR_LINKEDIN_URL = "https://www.linkedin.com/in/keithlihk/";

/** Browser-preview & hover-tooltip mirror of canonical `cogravity_core::OFFICIAL_GITHUB_REPO_URL`. */
const OFFICIAL_GITHUB_REPO_URL = "https://github.com/keithligh/CoGravity";

/** Client-side mirror of `cogravity_core::shortcut::shortcut_file_name` for immediate collision checks. */
function previewShortcutFileName(spaceName: string): string {
  const cleaned = spaceName
    .trim()
    .replace(/[\u0000-\u001f\u007f-\u009f<>:"/\\|?*]/g, " ")
    .replace(/ {2,}/g, " ")
    .trim()
    .replace(/\.+$/g, "")
    .trim();
  return `Antigravity (${cleaned || "Space"}).lnk`;
}

function isTauriRuntime(): boolean {
  return (
    typeof window !== "undefined" &&
    Boolean((window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__)
  );
}

function BrandMark() {
  return (
    <svg className="brand-mark" viewBox="0 0 36 36" fill="none" aria-hidden="true">
      <rect
        x="1.5"
        y="1.5"
        width="33"
        height="33"
        rx="9"
        fill="#111521"
        stroke="rgba(255,255,255,0.14)"
        strokeWidth="1"
      />
      <circle cx="18" cy="18" r="10.2" stroke="rgba(186,204,255,0.22)" strokeWidth="1" />
      <circle cx="14.2" cy="15.8" r="6" fill="url(#cg-indigo)" />
      <circle cx="22.4" cy="20.6" r="4.9" fill="url(#cg-emerald)" />
      <defs>
        <radialGradient
          id="cg-indigo"
          cx="0"
          cy="0"
          r="1"
          gradientUnits="userSpaceOnUse"
          gradientTransform="translate(12.2 13.4) rotate(48) scale(10.2)"
        >
          <stop stopColor="#A5B4FC" />
          <stop offset="1" stopColor="#4F46E5" />
        </radialGradient>
        <radialGradient
          id="cg-emerald"
          cx="0"
          cy="0"
          r="1"
          gradientUnits="userSpaceOnUse"
          gradientTransform="translate(20.6 18.6) rotate(48) scale(8.5)"
        >
          <stop stopColor="#6EE7B7" />
          <stop offset="1" stopColor="#059669" />
        </radialGradient>
      </defs>
    </svg>
  );
}

/** Miniature vector preview of CoGravity's color-badged Desktop shortcut icon. */
function SpaceBadgeIcon({
  badgeColor,
  surfaceColor,
  size = "md",
}: {
  badgeColor: string;
  surfaceColor: string;
  size?: "sm" | "md";
}) {
  const px = size === "sm" ? 22 : 34;
  return (
    <svg
      className={size === "sm" ? "space-badge-icon sm" : "space-badge-icon"}
      width={px}
      height={px}
      viewBox="0 0 36 36"
      fill="none"
      aria-hidden="true"
    >
      <rect
        x="1.5"
        y="1.5"
        width="33"
        height="33"
        rx="9"
        fill={surfaceColor}
        stroke="rgba(255,255,255,0.14)"
        strokeWidth="1.2"
      />
      <path
        d="M12.2 22.8L17.9 10.6L23.6 22.8"
        stroke="rgba(243,245,250,0.88)"
        strokeWidth="2.1"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <path
        d="M14.4 19.2H21.4"
        stroke="rgba(243,245,250,0.6)"
        strokeWidth="1.7"
        strokeLinecap="round"
      />
      <circle cx="27.2" cy="27.2" r="6.2" fill="#0b0d12" />
      <circle cx="27.2" cy="27.2" r="4.5" fill={badgeColor} />
    </svg>
  );
}

function IconPlus() {
  return (
    <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path
        d="M8 3.25V12.75M3.25 8H12.75"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinecap="round"
      />
    </svg>
  );
}

function IconArrowUpRight() {
  return (
    <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path
        d="M4.75 11.25L11.25 4.75M6 4.75H11.25V10"
        stroke="currentColor"
        strokeWidth="1.5"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function IconCheck() {
  return (
    <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path
        d="M3.5 8.4L6.6 11.4L12.5 4.8"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function IconShortcut() {
  return (
    <svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <rect
        x="2.25"
        y="2.25"
        width="11.5"
        height="11.5"
        rx="2.8"
        stroke="currentColor"
        strokeWidth="1.35"
      />
      <path
        d="M6 10L10 6M7 6H10V9"
        stroke="currentColor"
        strokeWidth="1.35"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function IconSparkles() {
  return (
    <svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path
        d="M8 2.25L9.35 6.65L13.75 8L9.35 9.35L8 13.75L6.65 9.35L2.25 8L6.65 6.65L8 2.25Z"
        stroke="currentColor"
        strokeWidth="1.3"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function IconSettings() {
  return (
    <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path
        d="M2.5 4.5H13.5M2.5 11.5H13.5"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinecap="round"
      />
      <circle cx="5.5" cy="4.5" r="1.75" fill="#0f1219" stroke="currentColor" strokeWidth="1.4" />
      <circle cx="10.5" cy="11.5" r="1.75" fill="#0f1219" stroke="currentColor" strokeWidth="1.4" />
    </svg>
  );
}

function IconHelp() {
  return (
    <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <circle cx="8" cy="8" r="6" stroke="currentColor" strokeWidth="1.35" />
      <path
        d="M6.4 6.2C6.55 5.35 7.22 4.8 8.05 4.8C8.96 4.8 9.65 5.42 9.65 6.24C9.65 7.05 9.05 7.45 8.45 7.82C8.08 8.05 7.95 8.32 7.95 8.85"
        stroke="currentColor"
        strokeWidth="1.35"
        strokeLinecap="round"
      />
      <circle cx="8" cy="11.1" r="0.75" fill="currentColor" />
    </svg>
  );
}

function IconMore() {
  return (
    <svg width="15" height="15" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <circle cx="3.5" cy="8" r="1.2" fill="currentColor" />
      <circle cx="8" cy="8" r="1.2" fill="currentColor" />
      <circle cx="12.5" cy="8" r="1.2" fill="currentColor" />
    </svg>
  );
}

function IconFolder() {
  return (
    <svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path
        d="M2.25 4.25C2.25 3.56 2.81 3 3.5 3H6.3L7.55 4.5H12.5C13.19 4.5 13.75 5.06 13.75 5.75V11.75C13.75 12.44 13.19 13 12.5 13H3.5C2.81 13 2.25 12.44 2.25 11.75V4.25Z"
        stroke="currentColor"
        strokeWidth="1.3"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function IconCopy() {
  return (
    <svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <rect
        x="5.5"
        y="5.5"
        width="8"
        height="8"
        rx="1.8"
        stroke="currentColor"
        strokeWidth="1.3"
      />
      <path
        d="M10.5 5.5V3.8C10.5 3.08 9.92 2.5 9.2 2.5H3.8C3.08 2.5 2.5 3.08 2.5 3.8V9.2C2.5 9.92 3.08 10.5 3.8 10.5H5.5"
        stroke="currentColor"
        strokeWidth="1.3"
        strokeLinecap="round"
      />
    </svg>
  );
}

function IconLinkedIn() {
  return (
    <svg
      className="linkedin-icon"
      width="13"
      height="13"
      viewBox="0 0 16 16"
      fill="none"
      aria-hidden="true"
    >
      <rect
        x="1.25"
        y="1.25"
        width="13.5"
        height="13.5"
        rx="3"
        stroke="currentColor"
        strokeWidth="1.35"
      />
      <circle cx="5.2" cy="5.1" r="0.95" fill="currentColor" />
      <path d="M5.2 7.1V11.35" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" />
      <path d="M7.85 11.35V7.1" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" />
      <path
        d="M7.85 8.55C7.85 7.6 8.55 7.05 9.45 7.05C10.35 7.05 11 7.62 11 8.65V11.35"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function IconGitHub() {
  return (
    <svg
      className="github-icon"
      width="13"
      height="13"
      viewBox="0 0 16 16"
      fill="currentColor"
      aria-hidden="true"
    >
      <path d="M8 0.5C3.86 0.5 0.5 3.86 0.5 8c0 3.31 2.15 6.12 5.13 7.11.38.07.52-.16.52-.36 0-.18-.01-.77-.01-1.4-2.09.45-2.53-.89-2.53-.89-.34-.87-.83-1.1-.83-1.1-.68-.46.05-.45.05-.45.75.05 1.15.77 1.15.77.67 1.14 1.75.81 2.18.62.07-.48.26-.81.47-1-1.67-.19-3.42-.83-3.42-3.71 0-.82.29-1.49.77-2.01-.08-.19-.33-.96.07-1.99 0 0 .63-.2 2.06.77a7.17 7.17 0 0 1 3.76 0c1.43-.97 2.06-.77 2.06-.77.4 1.03.15 1.8.07 1.99.48.52.77 1.19.77 2.01 0 2.89-1.76 3.52-3.43 3.71.27.23.51.69.51 1.39 0 1-.01 1.81-.01 2.06 0 .2.14.43.52.36A7.502 7.502 0 0 0 15.5 8C15.5 3.86 12.14 0.5 8 0.5Z" />
    </svg>
  );
}

function Spinner() {
  return <span className="inline-spinner" aria-hidden="true" />;
}

function readPreviewAcceptedTermsVersion(): number {
  try {
    const raw = window.localStorage.getItem(TERMS_ACCEPTED_STORAGE_KEY);
    const parsed = raw ? Number.parseInt(raw, 10) : 0;
    return Number.isFinite(parsed) && parsed > 0 ? parsed : 0;
  } catch {
    return 0;
  }
}

export default function App() {
  const desktopBridge = isTauriRuntime();

  const [initialLoaded, setInitialLoaded] = useState(!desktopBridge);
  const [dashboard, setDashboard] = useState<DashboardState>(() => ({
    appVersion: "0.1.7",
    portableMode: false,
    uiLanguage: DEFAULT_UI_LANGUAGE,
    termsAccepted: desktopBridge
      ? false
      : readPreviewAcceptedTermsVersion() >= CURRENT_TERMS_VERSION,
    termsVersion: CURRENT_TERMS_VERSION,
    antigravityFound: false,
    antigravityPath: null,
    spacesRoot: "",
    mainAccount: { email: null, signedIn: false, running: false },
    themes: DEFAULT_THEMES,
    spaces: [],
    lastLaunchError: null,
  }));
  const [uiLanguage, setUiLanguage] = useState<UiLanguage>(() => {
    try {
      return normalizeUiLanguage(window.localStorage.getItem(UI_LANGUAGE_STORAGE_KEY));
    } catch {
      return DEFAULT_UI_LANGUAGE;
    }
  });
  const uiLanguageRef = useRef<UiLanguage>(uiLanguage);
  uiLanguageRef.current = uiLanguage;
  const langMutationSeqRef = useRef(0);
  const pendingLangSavesRef = useRef(0);
  const langSaveChainRef = useRef<Promise<void>>(Promise.resolve());
  const termsAcceptSeqRef = useRef(0);
  const dashboardMutationSeqRef = useRef(0);
  const refreshReqSeqRef = useRef(0);
  const latestAppliedRefreshSeqRef = useRef(0);
  const backgroundPollInFlightRef = useRef(false);
  const lastLaunchErrorRef = useRef<string | null>(null);
  const t = MESSAGES[uiLanguage];

  const [notice, setNotice] = useState<{ kind: "info" | "error"; text: string } | null>(null);
  const [modalError, setModalError] = useState<string | null>(null);
  const [busyAction, setBusyAction] = useState<BusyAction | null>(null);

  const [editorMode, setEditorMode] = useState<"create" | "edit" | null>(null);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [formName, setFormName] = useState("");
  const [formThemeId, setFormThemeId] = useState("indigo");
  const [formShortcut, setFormShortcut] = useState(true);
  const [formShareSkills, setFormShareSkills] = useState(true);

  const [deleteTargetId, setDeleteTargetId] = useState<string | null>(null);
  const [switchTargetId, setSwitchTargetId] = useState<string | null>(null);
  const [showSettings, setShowSettings] = useState(false);
  const [showGuide, setShowGuide] = useState(false);
  const [showTerms, setShowTerms] = useState(false);
  const [termsChecked, setTermsChecked] = useState(false);
  const [acceptingTerms, setAcceptingTerms] = useState(false);
  const [showOnboarding, setShowOnboarding] = useState(false);
  const [openMenuSpaceId, setOpenMenuSpaceId] = useState<string | null>(null);

  const termsGateRequired = initialLoaded && !dashboard.termsAccepted;
  const termsModalOpen = termsGateRequired || showTerms;
  const isBusy = busyAction !== null;

  const deleteTarget = deleteTargetId
    ? dashboard.spaces.find((s) => s.id === deleteTargetId) ?? null
    : null;
  const switchTarget = switchTargetId
    ? dashboard.spaces.find((s) => s.id === switchTargetId) ?? null
    : null;
  const editingSpace = editingId
    ? dashboard.spaces.find((s) => s.id === editingId) ?? null
    : null;

  const activeModalKey = termsGateRequired
    ? "terms:gate"
    : showTerms
      ? "terms:view"
      : editorMode
        ? `editor:${editorMode}:${editingId ?? "new"}`
        : switchTarget
          ? `switch:${switchTarget.id}`
          : deleteTarget
            ? `delete:${deleteTarget.id}`
            : showSettings
              ? "settings"
              : showGuide
                ? "guide"
                : null;

  const trimmedFormName = formName.trim();
  const candidateShortcutLower =
    trimmedFormName.length > 0 ? previewShortcutFileName(trimmedFormName).toLowerCase() : "";
  const duplicateNameConflict =
    trimmedFormName.length > 0 &&
    dashboard.spaces.some(
      (s) =>
        s.id !== editingId &&
        (s.name.trim().toLowerCase() === trimmedFormName.toLowerCase() ||
          s.shortcutName.toLowerCase() === candidateShortcutLower),
    );

  function bumpDashboardMutation() {
    dashboardMutationSeqRef.current += 1;
  }

  async function refresh(options?: { background?: boolean }) {
    if (!desktopBridge) return;
    const isBackground = Boolean(options?.background);
    if (isBackground) {
      if (backgroundPollInFlightRef.current) return;
      backgroundPollInFlightRef.current = true;
    }
    const reqSeq = ++refreshReqSeqRef.current;
    const mutSeqBefore = dashboardMutationSeqRef.current;
    const seqBefore = langMutationSeqRef.current;
    const termsSeqBefore = termsAcceptSeqRef.current;
    const hadPendingSave = pendingLangSavesRef.current > 0;
    try {
      const state = await invoke<DashboardState>("get_dashboard_state");
      if (
        mutSeqBefore !== dashboardMutationSeqRef.current ||
        reqSeq < latestAppliedRefreshSeqRef.current
      ) {
        return;
      }
      latestAppliedRefreshSeqRef.current = reqSeq;
      setDashboard((prev) =>
        termsAcceptSeqRef.current !== termsSeqBefore
          ? { ...state, termsAccepted: prev.termsAccepted || state.termsAccepted }
          : state,
      );
      let activeLang = uiLanguageRef.current;
      if (
        !hadPendingSave &&
        pendingLangSavesRef.current === 0 &&
        langMutationSeqRef.current === seqBefore &&
        state.uiLanguage !== undefined
      ) {
        activeLang = normalizeUiLanguage(state.uiLanguage);
        if (activeLang !== uiLanguageRef.current) {
          uiLanguageRef.current = activeLang;
          setUiLanguage(activeLang);
        }
        try {
          window.localStorage.setItem(UI_LANGUAGE_STORAGE_KEY, activeLang);
        } catch {
          // Ignore storage access errors in restricted contexts.
        }
      }
      if (state.lastLaunchError && state.lastLaunchError !== lastLaunchErrorRef.current) {
        lastLaunchErrorRef.current = state.lastLaunchError;
        setNotice({
          kind: "error",
          text: localizeBackendError(state.lastLaunchError, activeLang),
        });
      }
    } catch (err) {
      if (
        mutSeqBefore === dashboardMutationSeqRef.current &&
        reqSeq >= latestAppliedRefreshSeqRef.current
      ) {
        const activeMessages = MESSAGES[uiLanguageRef.current];
        setNotice({ kind: "error", text: activeMessages.noticeLoadFailed(String(err)) });
      }
    } finally {
      if (isBackground) {
        backgroundPollInFlightRef.current = false;
      }
      setInitialLoaded(true);
    }
  }

  function handleSelectLanguage(next: UiLanguage) {
    if (next === uiLanguageRef.current) return;
    langMutationSeqRef.current += 1;
    uiLanguageRef.current = next;
    setUiLanguage(next);
    try {
      window.localStorage.setItem(UI_LANGUAGE_STORAGE_KEY, next);
    } catch {
      // Ignore storage access errors in restricted contexts.
    }
    if (!desktopBridge) return;
    pendingLangSavesRef.current += 1;
    langSaveChainRef.current = langSaveChainRef.current.then(async () => {
      try {
        await invoke<string>("set_ui_language", { language: next });
      } catch (err) {
        setNotice({
          kind: "error",
          text: MESSAGES[uiLanguageRef.current].noticeLanguageSaveFailed(String(err)),
        });
      } finally {
        pendingLangSavesRef.current = Math.max(0, pendingLangSavesRef.current - 1);
      }
    });
  }

  useEffect(() => {
    document.documentElement.lang = uiLanguage;
    document.title = t.documentTitle;
  }, [uiLanguage, t.documentTitle]);

  useEffect(() => {
    if (!desktopBridge) return;
    void refresh();
    const timer = setInterval(() => void refresh({ background: true }), 3000);
    return () => clearInterval(timer);
  }, [desktopBridge]);

  // Lock background page scroll while any modal is open to avoid double scrollbars.
  useEffect(() => {
    if (!activeModalKey) return;
    const prevBodyOverflow = document.body.style.overflow;
    const prevHtmlOverflow = document.documentElement.style.overflow;
    document.body.style.overflow = "hidden";
    document.documentElement.style.overflow = "hidden";
    return () => {
      document.body.style.overflow = prevBodyOverflow;
      document.documentElement.style.overflow = prevHtmlOverflow;
    };
  }, [activeModalKey]);

  // Auto-dismiss transient info toasts; keep error toasts pinned until dismissed.
  useEffect(() => {
    if (!notice || notice.kind !== "info") return;
    const timer = window.setTimeout(() => {
      setNotice((curr) => (curr === notice ? null : curr));
    }, 5500);
    return () => window.clearTimeout(timer);
  }, [notice]);

  // Close Space card More (⋯) popover on outside click or Escape.
  useEffect(() => {
    if (!openMenuSpaceId) return;
    function onPointerDown(e: MouseEvent) {
      const target = e.target as HTMLElement | null;
      if (target && target.closest(".space-menu-wrap")) return;
      setOpenMenuSpaceId(null);
    }
    function onKeyDown(e: KeyboardEvent) {
      if (e.key === "Escape") {
        setOpenMenuSpaceId(null);
      }
    }
    document.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [openMenuSpaceId]);

  // Escape closes non-blocking modals cleanly.
  useEffect(() => {
    if (!activeModalKey) return;
    function onKeyDown(e: KeyboardEvent) {
      if (e.key !== "Escape") return;
      if (termsGateRequired || isBusy || acceptingTerms) return;
      setEditorMode(null);
      setEditingId(null);
      setDeleteTargetId(null);
      setSwitchTargetId(null);
      setShowSettings(false);
      setShowGuide(false);
      setShowTerms(false);
      setModalError(null);
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [activeModalKey, isBusy, termsGateRequired, acceptingTerms]);

  const activeCount = dashboard.spaces.filter((s) => s.running).length;
  const hasSpaces = dashboard.spaces.length > 0;
  const onboardingVisible = !hasSpaces || showOnboarding;
  const themes = dashboard.themes.length > 0 ? dashboard.themes : DEFAULT_THEMES;

  useEffect(() => {
    if (dashboard.spaces.length === 0 && showOnboarding) {
      setShowOnboarding(false);
    }
  }, [dashboard.spaces.length, showOnboarding]);

  function nextDefaultSpaceName(): string {
    const existing = new Set(dashboard.spaces.map((s) => s.name.trim().toLowerCase()));
    let n = 2;
    while (
      existing.has(t.defaultSpaceName(n).toLowerCase()) ||
      existing.has(`account ${n}`)
    ) {
      n += 1;
    }
    return t.defaultSpaceName(n);
  }

  function openCreateModal() {
    setOpenMenuSpaceId(null);
    const palette = themes[dashboard.spaces.length % themes.length]?.id ?? "indigo";
    setModalError(null);
    setEditorMode("create");
    setEditingId(null);
    setFormName(nextDefaultSpaceName());
    setFormThemeId(palette);
    setFormShortcut(true);
    setFormShareSkills(true);
  }

  function openEditModal(space: SpaceView) {
    setOpenMenuSpaceId(null);
    setModalError(null);
    setEditorMode("edit");
    setEditingId(space.id);
    setFormName(space.name);
    setFormThemeId(space.themeId);
    setFormShortcut(space.hasDesktopShortcut);
    setFormShareSkills(space.shareSkillsAndPlugins);
  }

  function clearEditorModal() {
    setEditorMode(null);
    setEditingId(null);
    setModalError(null);
  }

  function dismissEditorModal() {
    if (isBusy) return;
    clearEditorModal();
  }

  function dismissSwitchModal() {
    if (isBusy) return;
    setSwitchTargetId(null);
    setModalError(null);
  }

  function dismissDeleteModal() {
    if (isBusy) return;
    setDeleteTargetId(null);
    setModalError(null);
  }

  function dismissSettingsModal() {
    if (isBusy) return;
    setShowSettings(false);
    setModalError(null);
  }

  function dismissGuideModal() {
    if (isBusy) return;
    setShowGuide(false);
    setModalError(null);
  }

  function dismissTermsModal() {
    if (termsGateRequired || acceptingTerms) return;
    setShowTerms(false);
    setModalError(null);
  }

  function openTermsViewer() {
    setOpenMenuSpaceId(null);
    setModalError(null);
    setShowSettings(false);
    setShowGuide(false);
    setShowTerms(true);
  }

  async function handleAcceptTerms() {
    if (!termsChecked || acceptingTerms) return;
    setAcceptingTerms(true);
    setModalError(null);
    try {
      if (!desktopBridge) {
        try {
          window.localStorage.setItem(
            TERMS_ACCEPTED_STORAGE_KEY,
            String(dashboard.termsVersion || CURRENT_TERMS_VERSION),
          );
        } catch {
          // Ignore storage errors in restricted contexts.
        }
        setDashboard((prev) => ({ ...prev, termsAccepted: true }));
        setShowTerms(false);
        setTermsChecked(false);
        setNotice({ kind: "info", text: MESSAGES[uiLanguageRef.current].noticeTermsAccepted });
        return;
      }

      const nextState = await invoke<DashboardState>("accept_terms");
      termsAcceptSeqRef.current += 1;
      bumpDashboardMutation();
      setDashboard(nextState);
      setShowTerms(false);
      setTermsChecked(false);
      setNotice({ kind: "info", text: MESSAGES[uiLanguageRef.current].noticeTermsAccepted });
    } catch (err) {
      setModalError(MESSAGES[uiLanguageRef.current].noticeTermsSaveFailed(String(err)));
    } finally {
      setAcceptingTerms(false);
    }
  }

  async function handleDeclineTerms() {
    if (acceptingTerms) return;
    if (!desktopBridge) {
      setModalError(MESSAGES[uiLanguageRef.current].noticeDeclinePreview);
      return;
    }
    try {
      await invoke("exit_app");
    } catch {
      window.close();
    }
  }

  async function submitSpace(launchNow: boolean) {
    if (!trimmedFormName || duplicateNameConflict || isBusy) return;

    if (!desktopBridge) {
      setNotice({ kind: "error", text: t.noticePreviewCannotCreate });
      clearEditorModal();
      return;
    }

    setBusyAction({
      id: editingId ?? "__create__",
      kind: editorMode === "create" ? (launchNow ? "create-launch" : "create-only") : "save",
    });
    setNotice(null);
    setModalError(null);
    try {
      if (editorMode === "create") {
        const created = await invoke<SpaceView>("create_space", {
          input: {
            name: trimmedFormName,
            themeId: formThemeId,
            shareSkillsAndPlugins: formShareSkills,
            createShortcut: formShortcut,
            launchNow,
          },
        });
        setShowOnboarding(false);
        const activeMessages = MESSAGES[uiLanguageRef.current];
        setNotice({
          kind: "info",
          text: launchNow
            ? activeMessages.noticeCreatedAndLaunched(created.name)
            : activeMessages.noticeCreatedOnly(created.name, created.hasDesktopShortcut),
        });
      } else if (editorMode === "edit" && editingId) {
        const updated = await invoke<SpaceView>("update_space_config", {
          input: {
            id: editingId,
            name: trimmedFormName,
            themeId: formThemeId,
            shareSkillsAndPlugins: formShareSkills,
            createShortcut: formShortcut,
          },
        });
        setNotice({
          kind: "info",
          text: MESSAGES[uiLanguageRef.current].noticeSavedChanges(updated.name),
        });
      }
      clearEditorModal();
      bumpDashboardMutation();
      await refresh();
    } catch (err) {
      const rawText = String(err);
      const text = localizeBackendError(rawText, uiLanguageRef.current);
      const isPartialSave =
        (editorMode === "create" && rawText.includes("was created, but")) ||
        (editorMode === "edit" && rawText.includes("was updated, but"));
      if (isPartialSave) {
        clearEditorModal();
        setNotice({ kind: "error", text });
        bumpDashboardMutation();
        await refresh();
      } else {
        setModalError(text);
      }
    } finally {
      setBusyAction(null);
    }
  }

  async function handleFormSubmit(e: FormEvent) {
    e.preventDefault();
    await submitSpace(editorMode === "create");
  }

  async function handleLaunch(space: SpaceView) {
    setOpenMenuSpaceId(null);
    if (!desktopBridge) {
      setNotice({ kind: "error", text: t.noticePreviewCannotLaunch });
      return;
    }
    setBusyAction({ id: space.id, kind: "launch" });
    setNotice(null);
    try {
      await invoke<number>("launch_space", { id: space.id });
      const activeMessages = MESSAGES[uiLanguageRef.current];
      setNotice({
        kind: "info",
        text: space.account.signedIn
          ? activeMessages.noticeOpenedSignedIn(space.name, space.account.email)
          : activeMessages.noticeOpenedFirstSignIn(space.name),
      });
      bumpDashboardMutation();
      await refresh();
    } catch (err) {
      setNotice({
        kind: "error",
        text: localizeBackendError(String(err), uiLanguageRef.current),
      });
    } finally {
      setBusyAction(null);
    }
  }

  async function handleFocus(space: SpaceView) {
    setOpenMenuSpaceId(null);
    if (!desktopBridge) return;
    setBusyAction({ id: space.id, kind: "focus" });
    try {
      await invoke("focus_space", { id: space.id });
    } catch (err) {
      setNotice({
        kind: "error",
        text: localizeBackendError(String(err), uiLanguageRef.current),
      });
    } finally {
      setBusyAction(null);
    }
  }

  async function handleStop(space: SpaceView) {
    setOpenMenuSpaceId(null);
    if (!desktopBridge) return;
    setBusyAction({ id: space.id, kind: "stop" });
    setNotice(null);
    try {
      await invoke("stop_space", { id: space.id });
      setNotice({
        kind: "info",
        text: MESSAGES[uiLanguageRef.current].noticeClosedSpace(space.name),
      });
    } catch (err) {
      setNotice({
        kind: "error",
        text: localizeBackendError(String(err), uiLanguageRef.current),
      });
    } finally {
      bumpDashboardMutation();
      await refresh();
      setBusyAction(null);
    }
  }

  async function handleToggleShortcut(space: SpaceView) {
    setOpenMenuSpaceId(null);
    if (!desktopBridge) return;
    setBusyAction({ id: space.id, kind: "shortcut" });
    setNotice(null);
    try {
      const enabled = await invoke<boolean>("toggle_space_shortcut", {
        id: space.id,
        enabled: !space.hasDesktopShortcut,
      });
      const activeMessages = MESSAGES[uiLanguageRef.current];
      setNotice({
        kind: "info",
        text: enabled
          ? activeMessages.noticeShortcutAdded(space.shortcutName)
          : activeMessages.noticeShortcutRemoved(space.name),
      });
      bumpDashboardMutation();
      await refresh();
    } catch (err) {
      setNotice({
        kind: "error",
        text: localizeBackendError(String(err), uiLanguageRef.current),
      });
    } finally {
      setBusyAction(null);
    }
  }

  async function handleRepair(space: SpaceView) {
    setOpenMenuSpaceId(null);
    if (!desktopBridge) return;
    setBusyAction({ id: space.id, kind: "repair" });
    setNotice(null);
    try {
      const freed = await invoke<number>("repair_space", { id: space.id });
      const mb = (freed / (1024 * 1024)).toFixed(1);
      setNotice({
        kind: "info",
        text: MESSAGES[uiLanguageRef.current].noticeRepairedSpace(space.name, mb),
      });
      bumpDashboardMutation();
      await refresh();
    } catch (err) {
      setNotice({
        kind: "error",
        text: localizeBackendError(String(err), uiLanguageRef.current),
      });
    } finally {
      setBusyAction(null);
    }
  }

  async function handleConfirmSwitchAccount(closeFirst: boolean) {
    if (!switchTarget || !desktopBridge || isBusy) return;
    const target = switchTarget;
    const targetId = target.id;
    setBusyAction({ id: targetId, kind: closeFirst ? "close-switch" : "switch" });
    setNotice(null);
    setModalError(null);
    try {
      if (closeFirst) {
        await invoke("stop_space", { id: targetId });
      }
      await invoke<SpaceView>("reset_space_account", { id: targetId });
      setSwitchTargetId((curr) => (curr === targetId ? null : curr));
      setNotice({
        kind: "info",
        text: MESSAGES[uiLanguageRef.current].noticeSignedOutSpace(target.name),
      });
      bumpDashboardMutation();
      await refresh();
    } catch (err) {
      setModalError(localizeBackendError(String(err), uiLanguageRef.current));
      bumpDashboardMutation();
      await refresh();
    } finally {
      setBusyAction(null);
    }
  }

  async function handleConfirmDelete(closeFirst: boolean) {
    if (!deleteTarget || !desktopBridge || isBusy) return;
    const target = deleteTarget;
    const targetId = target.id;
    setBusyAction({ id: targetId, kind: closeFirst ? "close-delete" : "delete" });
    setNotice(null);
    setModalError(null);
    try {
      if (closeFirst) {
        await invoke("stop_space", { id: targetId });
      }
      await invoke("delete_space", { id: targetId });
      setDeleteTargetId((curr) => (curr === targetId ? null : curr));
      setNotice({
        kind: "info",
        text: MESSAGES[uiLanguageRef.current].noticeRemovedSpace(target.name),
      });
      bumpDashboardMutation();
      await refresh();
    } catch (err) {
      setModalError(localizeBackendError(String(err), uiLanguageRef.current));
      bumpDashboardMutation();
      await refresh();
    } finally {
      setBusyAction(null);
    }
  }

  async function handleLocateAntigravity() {
    if (!desktopBridge) {
      const msg = t.noticeFilePickerDesktopOnly;
      if (showSettings) {
        setModalError(msg);
      } else {
        setNotice({ kind: "error", text: msg });
      }
      return;
    }
    try {
      const selected = await open({
        directory: false,
        multiple: false,
        filters: [{ name: "Antigravity 2.0", extensions: ["exe"] }],
      });
      if (typeof selected !== "string") return;
      const state = await invoke<DashboardState>("set_antigravity_path", { path: selected });
      bumpDashboardMutation();
      setDashboard(state);
      setModalError(null);
      setNotice({
        kind: "info",
        text: MESSAGES[uiLanguageRef.current].noticeConnectedAntigravity(selected),
      });
    } catch (err) {
      const text = localizeBackendError(String(err), uiLanguageRef.current);
      if (showSettings) {
        setModalError(text);
      } else {
        setNotice({ kind: "error", text });
      }
    }
  }

  async function handleOpenManagedFolder(spaceId: string | null) {
    setOpenMenuSpaceId(null);
    if (!desktopBridge) {
      const msg = t.noticeOpenFolderPreviewOnly;
      if (showSettings) {
        setModalError(msg);
      } else {
        setNotice({ kind: "error", text: msg });
      }
      return;
    }
    try {
      await invoke("open_managed_folder", { spaceId });
    } catch (err) {
      const text = localizeBackendError(String(err), uiLanguageRef.current);
      if (showSettings) {
        setModalError(text);
      } else {
        setNotice({ kind: "error", text });
      }
    }
  }

  async function handleCopySpacesRoot() {
    if (!dashboard.spacesRoot) return;
    try {
      await navigator.clipboard.writeText(dashboard.spacesRoot);
      setNotice({ kind: "info", text: t.noticeCopiedPath });
    } catch {
      setModalError(t.noticeCopyFailed);
    }
  }

  async function handleOpenCreatorLinkedin(e: ReactMouseEvent<HTMLAnchorElement>) {
    e.preventDefault();
    if (desktopBridge) {
      try {
        await invoke("open_creator_linkedin");
      } catch (err) {
        const lang = uiLanguageRef.current;
        const text = MESSAGES[lang].noticeOpenLinkedinFailed(
          localizeBackendError(String(err), lang),
        );
        if (showGuide || showSettings) {
          setModalError(text);
        } else {
          setNotice({ kind: "error", text });
        }
      }
      return;
    }
    window.open(CREATOR_LINKEDIN_URL, "_blank", "noopener,noreferrer");
  }

  async function handleOpenOfficialGithub(e: ReactMouseEvent<HTMLAnchorElement>) {
    e.preventDefault();
    if (desktopBridge) {
      try {
        await invoke("open_official_github");
      } catch (err) {
        const lang = uiLanguageRef.current;
        const text = MESSAGES[lang].noticeOpenGithubFailed(
          localizeBackendError(String(err), lang),
        );
        if (showGuide || showSettings || termsModalOpen) {
          setModalError(text);
        } else {
          setNotice({ kind: "error", text });
        }
      }
      return;
    }
    window.open(OFFICIAL_GITHUB_REPO_URL, "_blank", "noopener,noreferrer");
  }

  return (
    <div className="app-shell">
      {!initialLoaded && (
        <div className="boot-skeleton">
          <div className="app-toolbar">
            <div className="toolbar-inner">
              <div className="toolbar-brand">
                <BrandMark />
                <h1>CoGravity</h1>
              </div>
              <span className="status-chip">{t.bootLoadingLabel}</span>
            </div>
          </div>
          <div className="main-stage">
            <div className="surface-card skeleton-bar" />
            <div className="surface-card skeleton-panel" />
          </div>
        </div>
      )}

      {initialLoaded && dashboard.termsAccepted && (
        <>
          <header className="app-toolbar">
            <nav className="toolbar-inner" aria-label={t.navAriaLabel}>
              <div className="toolbar-brand">
                <BrandMark />
                <div className="brand-inline">
                  <h1>CoGravity</h1>
                  {dashboard.portableMode && (
                    <span className="mode-pill">{t.portableBadge}</span>
                  )}
                </div>

                {desktopBridge ? (
                  dashboard.antigravityFound ? (
                    <span
                      className="status-chip ready tabular"
                      title={dashboard.antigravityPath ?? ""}
                    >
                      <span className="status-dot ready" />
                      {activeCount > 0 ? t.statusActiveSpaces(activeCount) : t.statusReady}
                    </span>
                  ) : (
                    <button
                      type="button"
                      className="status-chip warn"
                      onClick={handleLocateAntigravity}
                    >
                      {t.statusLocateAntigravity}
                    </button>
                  )
                ) : (
                  <span className="status-chip preview">{t.statusBrowserPreview}</span>
                )}
              </div>

              <div className="toolbar-controls">
                <div className="lang-switch" role="group" aria-label={t.languageSwitcherLabel}>
                  {LANGUAGE_OPTIONS.map((opt) => (
                    <button
                      key={opt.code}
                      type="button"
                      lang={opt.code}
                      className={uiLanguage === opt.code ? "lang-btn active" : "lang-btn"}
                      aria-pressed={uiLanguage === opt.code}
                      title={opt.ariaLabel}
                      onClick={() => handleSelectLanguage(opt.code)}
                    >
                      {opt.shortLabel}
                    </button>
                  ))}
                </div>

                <button
                  type="button"
                  className="toolbar-btn"
                  onClick={() => {
                    setOpenMenuSpaceId(null);
                    setModalError(null);
                    setShowSettings(true);
                  }}
                >
                  <IconSettings />
                  <span>{t.settingsButtonLabel}</span>
                </button>

                <button
                  type="button"
                  className="toolbar-btn"
                  onClick={() => {
                    setOpenMenuSpaceId(null);
                    setModalError(null);
                    setShowGuide(true);
                  }}
                  title={t.helpButtonTitle}
                >
                  <IconHelp />
                  <span>{t.helpButtonLabel}</span>
                </button>

                <button
                  type="button"
                  className="btn-primary"
                  onClick={openCreateModal}
                  disabled={isBusy}
                >
                  <IconPlus />
                  <span>{t.newSpaceButton}</span>
                </button>
              </div>
            </nav>
          </header>

          <main className="main-stage">
            {!desktopBridge && (
              <div className="inline-banner info">
                <span>
                  {t.previewBannerBeforeCode}
                  <code>CoGravity.exe</code>
                  {t.previewBannerAfterCode}
                </span>
              </div>
            )}

            <section className="surface-card primary-card" aria-label={t.primarySectionAria}>
              <div className="primary-identity">
                <span
                  className={
                    dashboard.mainAccount.running ? "status-dot ready" : "status-dot muted"
                  }
                />
                <div className="primary-copy">
                  <div className="primary-title-row">
                    <span className="primary-title">{t.primaryTitle}</span>
                    {dashboard.mainAccount.email ? (
                      <span className="primary-email" title={dashboard.mainAccount.email}>
                        {dashboard.mainAccount.email}
                      </span>
                    ) : dashboard.mainAccount.signedIn ? (
                      <span className="primary-email">{t.primarySignedIn}</span>
                    ) : null}
                  </div>
                  <p className="primary-note">{t.primaryNote}</p>
                </div>
              </div>

              <span
                className={
                  dashboard.mainAccount.running ? "state-pill live" : "state-pill idle"
                }
              >
                {dashboard.mainAccount.running ? t.primaryStateActive : t.primaryStateMain}
              </span>
            </section>

            {onboardingVisible && (
              <section
                id="welcome-guide-panel"
                className={
                  hasSpaces
                    ? "surface-card onboarding-panel compact"
                    : "surface-card onboarding-panel"
                }
                aria-label={t.welcomeSectionAria}
              >
                <div className="onboarding-head">
                  <div className="onboarding-copy">
                    <h2>{t.welcomeHeadline}</h2>
                    <p>{t.welcomeSubtitle}</p>
                  </div>
                  {hasSpaces && (
                    <button
                      type="button"
                      className="btn-ghost"
                      onClick={() => setShowOnboarding(false)}
                    >
                      {t.hideWelcomeGuide}
                    </button>
                  )}
                </div>

                <div className="steps-strip">
                  <div className="step-col">
                    <div className="step-head">
                      <span className="step-badge">1</span>
                      <h3>{t.step1Title}</h3>
                    </div>
                    <p>{t.step1Body}</p>
                  </div>
                  <div className="step-col">
                    <div className="step-head">
                      <span className="step-badge">2</span>
                      <h3>{t.step2Title}</h3>
                    </div>
                    <p>{t.step2Body}</p>
                  </div>
                  <div className="step-col">
                    <div className="step-head">
                      <span className="step-badge">3</span>
                      <h3>{t.step3Title}</h3>
                    </div>
                    <p>{t.step3Body}</p>
                  </div>
                </div>

                {!hasSpaces && (
                  <div className="onboarding-actions">
                    <button
                      type="button"
                      className="btn-primary btn-lg"
                      onClick={openCreateModal}
                      disabled={isBusy}
                    >
                      <IconPlus />
                      <span>{t.createFirstSpaceCta}</span>
                    </button>
                    <button
                      type="button"
                      className="btn-secondary"
                      onClick={() => {
                        setModalError(null);
                        setShowGuide(true);
                      }}
                    >
                      {t.howIsolationWorks}
                    </button>
                  </div>
                )}
              </section>
            )}

            {hasSpaces && (
              <section className="spaces-section">
                <div className="section-head">
                  <div>
                    <h2>{t.spacesHeading}</h2>
                    <p className="section-hint">{t.spacesHint}</p>
                  </div>
                  <button
                    type="button"
                    className={showOnboarding ? "toolbar-btn active" : "toolbar-btn"}
                    onClick={() => setShowOnboarding((prev) => !prev)}
                  >
                    <IconSparkles />
                    <span>{showOnboarding ? t.hideWelcomeGuide : t.welcomeGuidePill}</span>
                  </button>
                </div>

                <div className="spaces-grid">
                  {dashboard.spaces.map((space) => {
                    const spaceBusy = busyAction?.id === space.id ? busyAction.kind : null;
                    const menuOpen = openMenuSpaceId === space.id;
                    const duplicateOwnerLabel =
                      space.duplicateAccountOf === "Primary Antigravity 2.0"
                        ? t.primaryTitle
                        : space.duplicateAccountOf;
                    const cardStyle = {
                      "--space-accent": space.badgeColor,
                    } as CSSProperties;

                    return (
                      <article
                        className={
                          menuOpen
                            ? "surface-card space-card menu-open"
                            : "surface-card space-card"
                        }
                        style={cardStyle}
                        key={space.id}
                      >
                        <div className="space-top">
                          <div className="space-identity">
                            <SpaceBadgeIcon
                              badgeColor={space.badgeColor}
                              surfaceColor={space.hubSurfaceColor}
                            />
                            <div className="space-title-col">
                              <h3 className="space-name" title={space.name}>
                                {space.name}
                              </h3>
                              <div className="space-account">
                                {space.account.email ? (
                                  <>
                                    <span
                                      className="account-email"
                                      title={space.account.email}
                                    >
                                      {space.account.email}
                                    </span>
                                    {space.account.tokenExpired && (
                                      <span className="tag-warn">
                                        {t.accountSignInAgainTag}
                                      </span>
                                    )}
                                  </>
                                ) : space.account.signedIn ? (
                                  <>
                                    <span className="account-email">
                                      {t.accountSignedInGeneric}
                                    </span>
                                    {space.account.tokenExpired && (
                                      <span className="tag-warn">
                                        {t.accountSignInAgainTag}
                                      </span>
                                    )}
                                  </>
                                ) : (
                                  <span className="account-placeholder">
                                    {t.accountFirstLaunchPlaceholder}
                                  </span>
                                )}
                              </div>
                            </div>
                          </div>

                          <span
                            className={
                              space.running
                                ? "state-pill live tabular"
                                : "state-pill idle tabular"
                            }
                          >
                            {space.running
                              ? t.spaceRunningState(space.ramMb)
                              : t.spaceReadyState}
                          </span>
                        </div>

                        {duplicateOwnerLabel && (
                          <div className="duplicate-alert">
                            <span>
                              {t.duplicateQuotaPrefix}
                              <strong>{duplicateOwnerLabel}</strong>
                              {t.duplicateQuotaSuffix}
                            </span>
                            <button
                              type="button"
                              className="duplicate-action"
                              onClick={() => {
                                setOpenMenuSpaceId(null);
                                setModalError(null);
                                setSwitchTargetId(space.id);
                              }}
                              disabled={isBusy}
                            >
                              {t.switchAccountButton}
                            </button>
                          </div>
                        )}

                        <div className="space-meta-tags">
                          <span
                            className={
                              space.hasDesktopShortcut
                                ? "meta-tag active"
                                : "meta-tag muted"
                            }
                            title={
                              space.hasDesktopShortcut ? space.shortcutName : undefined
                            }
                          >
                            <IconShortcut />
                            <span>
                              {space.hasDesktopShortcut
                                ? t.shortcutActivePill
                                : t.noShortcutPill}
                            </span>
                          </span>

                          <span className="meta-tag muted">
                            <IconSparkles />
                            <span>
                              {space.shareSkillsAndPlugins
                                ? t.skillsSharedPill
                                : t.isolatedPluginsPill}
                            </span>
                          </span>
                        </div>

                        <div className="space-footer">
                          <div className="space-primary-actions">
                            {space.running ? (
                              <>
                                <button
                                  type="button"
                                  className="btn-primary btn-sm"
                                  onClick={() => handleFocus(space)}
                                  disabled={isBusy}
                                >
                                  {spaceBusy === "focus" ? (
                                    <>
                                      <Spinner />
                                      <span>{t.busyFocusing}</span>
                                    </>
                                  ) : (
                                    <>
                                      <span>{t.bringToFront}</span>
                                      <IconArrowUpRight />
                                    </>
                                  )}
                                </button>
                                <button
                                  type="button"
                                  className="btn-secondary btn-sm danger-hover"
                                  onClick={() => handleStop(space)}
                                  disabled={isBusy}
                                >
                                  {spaceBusy === "stop" ? (
                                    <>
                                      <Spinner />
                                      <span>{t.busyClosing}</span>
                                    </>
                                  ) : (
                                    <span>{t.closeWindow}</span>
                                  )}
                                </button>
                              </>
                            ) : (
                              <button
                                type="button"
                                className="btn-primary btn-sm"
                                onClick={() => handleLaunch(space)}
                                disabled={isBusy}
                              >
                                {spaceBusy === "launch" ? (
                                  <>
                                    <Spinner />
                                    <span>{t.busyLaunching}</span>
                                  </>
                                ) : spaceBusy === "repair" ? (
                                  <>
                                    <Spinner />
                                    <span>{t.busyCleaning}</span>
                                  </>
                                ) : (
                                  <>
                                    <span>{t.launchAntigravity}</span>
                                    <IconArrowUpRight />
                                  </>
                                )}
                              </button>
                            )}
                          </div>

                          <div className="space-menu-wrap">
                            <button
                              type="button"
                              className={
                                menuOpen ? "btn-secondary btn-sm active" : "btn-secondary btn-sm"
                              }
                              onClick={() =>
                                setOpenMenuSpaceId((curr) =>
                                  curr === space.id ? null : space.id,
                                )
                              }
                              disabled={isBusy}
                              title={t.moreActionsLabel}
                            >
                              <IconMore />
                              <span>{t.moreActionsLabel}</span>
                            </button>

                            {menuOpen && (
                              <div className="space-menu-popover">
                                <button
                                  type="button"
                                  className="menu-item"
                                  onClick={() => openEditModal(space)}
                                >
                                  {t.menuEditSpace}
                                </button>
                                <button
                                  type="button"
                                  className="menu-item"
                                  onClick={() => void handleToggleShortcut(space)}
                                >
                                  {space.hasDesktopShortcut
                                    ? t.menuRemoveShortcut
                                    : t.menuAddShortcut}
                                </button>
                                <button
                                  type="button"
                                  className="menu-item"
                                  onClick={() => void handleOpenManagedFolder(space.id)}
                                >
                                  {t.menuOpenSpaceFolder}
                                </button>
                                {space.account.signedIn && (
                                  <button
                                    type="button"
                                    className="menu-item"
                                    onClick={() => {
                                      setOpenMenuSpaceId(null);
                                      setModalError(null);
                                      setSwitchTargetId(space.id);
                                    }}
                                  >
                                    {t.menuSwitchAccount}
                                  </button>
                                )}
                                <button
                                  type="button"
                                  className="menu-item"
                                  onClick={() => void handleRepair(space)}
                                  disabled={space.running}
                                >
                                  {space.running
                                    ? t.menuClearCacheRunning
                                    : t.menuClearCache}
                                </button>
                                <div className="menu-divider" />
                                <button
                                  type="button"
                                  className="menu-item danger"
                                  onClick={() => {
                                    setOpenMenuSpaceId(null);
                                    setModalError(null);
                                    setDeleteTargetId(space.id);
                                  }}
                                >
                                  {t.menuDeleteSpace}
                                </button>
                              </div>
                            )}
                          </div>
                        </div>
                      </article>
                    );
                  })}
                </div>
              </section>
            )}
          </main>

          <footer className="app-legal-footer" aria-label={t.footerAriaLabel}>
            <div className="footer-inner">
              <div className="footer-left">
                <a
                  href={CREATOR_LINKEDIN_URL}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="creator-credit-pill"
                  aria-label={t.creatorCreditAria}
                  title={CREATOR_LINKEDIN_URL}
                  onClick={(e) => void handleOpenCreatorLinkedin(e)}
                  onAuxClick={(e) => {
                    if (e.button === 1) void handleOpenCreatorLinkedin(e);
                  }}
                >
                  <IconLinkedIn />
                  <span>{t.creatorFullCredit}</span>
                  <span className="credit-arrow" aria-hidden="true">
                    ↗
                  </span>
                </a>
                <span className="footer-disclaimer-copy">{t.footerDisclaimerText}</span>
              </div>
              <div className="footer-right">
                <a
                  href={OFFICIAL_GITHUB_REPO_URL}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="btn-ghost legal-link github-footer-link"
                  aria-label={t.officialGithubAria}
                  title={OFFICIAL_GITHUB_REPO_URL}
                  onClick={(e) => void handleOpenOfficialGithub(e)}
                  onAuxClick={(e) => {
                    if (e.button === 1) void handleOpenOfficialGithub(e);
                  }}
                >
                  <IconGitHub />
                  <span>{t.officialGithubLink}</span>
                  <span className="credit-arrow" aria-hidden="true">
                    ↗
                  </span>
                </a>
                <button
                  type="button"
                  className="btn-ghost legal-link"
                  onClick={openTermsViewer}
                >
                  {t.viewTermsButton}
                </button>
              </div>
            </div>
          </footer>
        </>
      )}

      {notice && !termsGateRequired && (
        <div className="toast-viewport">
          <div className={`toast-card ${notice.kind}`}>
            <span>{notice.text}</span>
            <button
              type="button"
              className="toast-close"
              onClick={() => setNotice(null)}
              aria-label={t.dismissNoticeAria}
            >
              ×
            </button>
          </div>
        </div>
      )}

      {editorMode && (
        <div className="modal-backdrop" onClick={dismissEditorModal}>
          <form
            className="modal-dialog"
            onSubmit={handleFormSubmit}
            onClick={(e) => e.stopPropagation()}
          >
            <div className="modal-head">
              <h2>{editorMode === "create" ? t.createModalTitle : t.editModalTitle}</h2>
              <button
                type="button"
                className="modal-close"
                onClick={dismissEditorModal}
                disabled={isBusy}
                aria-label={t.closeModalAria}
              >
                ×
              </button>
            </div>

            <div className="modal-body">
              {modalError && (
                <div className="inline-banner error">
                  <span>{modalError}</span>
                </div>
              )}

              <div className="field-group">
                <label className="field-label" htmlFor="space-name-input">
                  {t.spaceNameLabel}
                </label>
                <input
                  id="space-name-input"
                  type="text"
                  className={duplicateNameConflict ? "text-input invalid" : "text-input"}
                  value={formName}
                  maxLength={48}
                  onChange={(e) => {
                    setFormName(e.target.value);
                    if (modalError) setModalError(null);
                  }}
                  placeholder={t.spaceNamePlaceholder}
                  required
                />
                {duplicateNameConflict && (
                  <span className="field-error">{t.duplicateSpaceNameError}</span>
                )}
                {editorMode === "edit" && editingSpace?.running && (
                  <span className="field-hint">{t.editRunningSpaceHint}</span>
                )}
              </div>

              <div className="field-group">
                <span className="field-label">{t.windowTintLabel}</span>
                <div className="swatch-grid">
                  {themes.map((theme) => (
                    <button
                      key={theme.id}
                      type="button"
                      className={
                        formThemeId === theme.id ? "swatch-btn selected" : "swatch-btn"
                      }
                      onClick={() => setFormThemeId(theme.id)}
                    >
                      <SpaceBadgeIcon
                        badgeColor={theme.badgeColor}
                        surfaceColor={theme.hubSurfaceColor}
                        size="sm"
                      />
                      <span>{t.themeLabels[theme.id] ?? theme.label}</span>
                    </button>
                  ))}
                </div>
              </div>

              <div className="toggle-stack">
                <label className="toggle-row">
                  <input
                    type="checkbox"
                    checked={formShortcut}
                    onChange={(e) => setFormShortcut(e.target.checked)}
                  />
                  <div>
                    <strong>{t.toggleShortcutTitle}</strong>
                    <span>{t.toggleShortcutDesc}</span>
                  </div>
                </label>

                <label className="toggle-row">
                  <input
                    type="checkbox"
                    checked={formShareSkills}
                    onChange={(e) => setFormShareSkills(e.target.checked)}
                  />
                  <div>
                    <strong>{t.toggleSkillsTitle}</strong>
                    <span>{t.toggleSkillsDesc}</span>
                  </div>
                </label>
              </div>
            </div>

            <div className="modal-actions">
              <button
                type="button"
                className="btn-secondary"
                onClick={dismissEditorModal}
                disabled={isBusy}
              >
                {t.cancelButton}
              </button>
              {editorMode === "create" ? (
                <>
                  <button
                    type="button"
                    className="btn-secondary"
                    onClick={() => void submitSpace(false)}
                    disabled={isBusy || !trimmedFormName || duplicateNameConflict}
                  >
                    {busyAction?.kind === "create-only" ? (
                      <>
                        <Spinner />
                        <span>{t.busyCreating}</span>
                      </>
                    ) : (
                      <span>{t.createOnlyButton}</span>
                    )}
                  </button>
                  <button
                    type="submit"
                    className="btn-primary"
                    disabled={isBusy || !trimmedFormName || duplicateNameConflict}
                  >
                    {busyAction?.kind === "create-launch" ? (
                      <>
                        <Spinner />
                        <span>{t.busyCreating}</span>
                      </>
                    ) : (
                      <>
                        <span>{t.createAndLaunchButton}</span>
                        <IconArrowUpRight />
                      </>
                    )}
                  </button>
                </>
              ) : (
                <button
                  type="submit"
                  className="btn-primary"
                  disabled={isBusy || !trimmedFormName || duplicateNameConflict}
                >
                  {busyAction?.kind === "save" ? (
                    <>
                      <Spinner />
                      <span>{t.busySaving}</span>
                    </>
                  ) : (
                    <>
                      <IconCheck />
                      <span>{t.saveChangesButton}</span>
                    </>
                  )}
                </button>
              )}
            </div>
          </form>
        </div>
      )}

      {switchTarget && (
        <div className="modal-backdrop" onClick={dismissSwitchModal}>
          <div className="modal-dialog modal-sm" onClick={(e) => e.stopPropagation()}>
            <div className="modal-head">
              <h2>{t.switchModalTitle(switchTarget.name)}</h2>
              <button
                type="button"
                className="modal-close"
                onClick={dismissSwitchModal}
                disabled={isBusy}
                aria-label={t.closeModalAria}
              >
                ×
              </button>
            </div>

            <div className="modal-body">
              {switchTarget.running && (
                <div className="inline-banner warn">
                  <span>{t.switchModalRunningNote}</span>
                </div>
              )}
              {modalError && (
                <div className="inline-banner error">
                  <span>{modalError}</span>
                </div>
              )}
              <p className="modal-copy">
                {t.switchModalBodyBeforeName(switchTarget.account.email)}
                <strong>{switchTarget.name}</strong>
                {t.switchModalBodyAfterName}
              </p>
            </div>

            <div className="modal-actions">
              <button
                type="button"
                className="btn-secondary"
                onClick={dismissSwitchModal}
                disabled={isBusy}
              >
                {t.cancelButton}
              </button>
              <button
                type="button"
                className="btn-primary"
                onClick={() => void handleConfirmSwitchAccount(switchTarget.running)}
                disabled={isBusy}
              >
                {busyAction?.kind === "close-switch" ? (
                  <>
                    <Spinner />
                    <span>{t.busyClosingAndSigningOut}</span>
                  </>
                ) : busyAction?.kind === "switch" ? (
                  <>
                    <Spinner />
                    <span>{t.busySigningOut}</span>
                  </>
                ) : (
                  <span>
                    {switchTarget.running
                      ? t.closeAndSignOutButton
                      : t.signOutSpaceButton}
                  </span>
                )}
              </button>
            </div>
          </div>
        </div>
      )}

      {deleteTarget && (
        <div className="modal-backdrop" onClick={dismissDeleteModal}>
          <div className="modal-dialog modal-sm" onClick={(e) => e.stopPropagation()}>
            <div className="modal-head">
              <h2>{t.deleteModalTitle(deleteTarget.name)}</h2>
              <button
                type="button"
                className="modal-close"
                onClick={dismissDeleteModal}
                disabled={isBusy}
                aria-label={t.closeModalAria}
              >
                ×
              </button>
            </div>

            <div className="modal-body">
              {deleteTarget.running && (
                <div className="inline-banner warn">
                  <span>{t.deleteModalRunningNote}</span>
                </div>
              )}
              {modalError && (
                <div className="inline-banner error">
                  <span>{modalError}</span>
                </div>
              )}
              <p className="modal-copy">{t.deleteModalBody}</p>
            </div>

            <div className="modal-actions">
              <button
                type="button"
                className="btn-secondary"
                onClick={dismissDeleteModal}
                disabled={isBusy}
              >
                {t.cancelButton}
              </button>
              <button
                type="button"
                className="btn-danger"
                onClick={() => void handleConfirmDelete(deleteTarget.running)}
                disabled={isBusy}
              >
                {busyAction?.kind === "close-delete" ? (
                  <>
                    <Spinner />
                    <span>{t.busyClosingAndDeleting}</span>
                  </>
                ) : busyAction?.kind === "delete" ? (
                  <>
                    <Spinner />
                    <span>{t.busyDeleting}</span>
                  </>
                ) : (
                  <span>
                    {deleteTarget.running ? t.closeAndDeleteButton : t.deleteSpaceButton}
                  </span>
                )}
              </button>
            </div>
          </div>
        </div>
      )}

      {showSettings && (
        <div className="modal-backdrop" onClick={dismissSettingsModal}>
          <div className="modal-dialog" onClick={(e) => e.stopPropagation()}>
            <div className="modal-head">
              <h2>{t.settingsModalTitle}</h2>
              <button
                type="button"
                className="modal-close"
                onClick={dismissSettingsModal}
                disabled={isBusy}
                aria-label={t.closeModalAria}
              >
                ×
              </button>
            </div>

            <div className="modal-body">
              {modalError && (
                <div className="inline-banner error">
                  <span>{modalError}</span>
                </div>
              )}

              <div className="settings-list">
                <div className="settings-row">
                  <span className="settings-label">{t.settingsLanguageLabel}</span>
                  <div className="settings-value-wrap">
                    <div className="lang-switch" role="group" aria-label={t.languageSwitcherLabel}>
                      {LANGUAGE_OPTIONS.map((opt) => (
                        <button
                          key={opt.code}
                          type="button"
                          lang={opt.code}
                          className={uiLanguage === opt.code ? "lang-btn active" : "lang-btn"}
                          aria-pressed={uiLanguage === opt.code}
                          title={opt.ariaLabel}
                          onClick={() => handleSelectLanguage(opt.code)}
                        >
                          {opt.shortLabel}
                        </button>
                      ))}
                    </div>
                  </div>
                </div>

                <div className="settings-row">
                  <span className="settings-label">{t.metaModeLabel}</span>
                  <div className="settings-value-wrap">
                    <code className="settings-code">
                      {dashboard.portableMode ? t.metaModePortable : t.metaModeInstalled}
                    </code>
                  </div>
                </div>

                <div className="settings-row">
                  <span className="settings-label">{t.metaAntigravityLabel}</span>
                  <div className="settings-value-wrap">
                    <code
                      className="settings-code"
                      title={dashboard.antigravityPath ?? t.metaNotDetectedYet}
                    >
                      {dashboard.antigravityPath ?? t.metaNotDetectedYet}
                    </code>
                    <button
                      type="button"
                      className="btn-secondary btn-xs"
                      onClick={handleLocateAntigravity}
                    >
                      {t.metaChangeButton}
                    </button>
                  </div>
                </div>

                <div className="settings-row">
                  <span className="settings-label">{t.metaSpacesFolderLabel}</span>
                  <div className="settings-value-wrap">
                    <code
                      className="settings-code"
                      title={dashboard.spacesRoot || t.metaNotDetectedYet}
                    >
                      {dashboard.spacesRoot || t.metaNotDetectedYet}
                    </code>
                    <div className="settings-btn-group">
                      <button
                        type="button"
                        className="btn-secondary btn-xs"
                        onClick={() => void handleOpenManagedFolder(null)}
                      >
                        <IconFolder />
                        <span>{t.settingsOpenFolderButton}</span>
                      </button>
                      {dashboard.spacesRoot && (
                        <button
                          type="button"
                          className="btn-secondary btn-xs"
                          onClick={() => void handleCopySpacesRoot()}
                        >
                          <IconCopy />
                          <span>{t.settingsCopyPathButton}</span>
                        </button>
                      )}
                    </div>
                  </div>
                </div>

                <div className="settings-row">
                  <span className="settings-label">{t.settingsLegalLabel}</span>
                  <div className="settings-value-wrap">
                    <span className="terms-badge-accepted tabular">
                      {t.termsAcceptedPill(dashboard.termsVersion)}
                    </span>
                    <button
                      type="button"
                      className="btn-secondary btn-xs"
                      onClick={openTermsViewer}
                    >
                      {t.viewTermsButton}
                    </button>
                  </div>
                </div>
              </div>
            </div>

            <div className="modal-actions">
              <button type="button" className="btn-primary" onClick={dismissSettingsModal}>
                {t.gotItButton}
              </button>
            </div>
          </div>
        </div>
      )}

      {showGuide && (
        <div className="modal-backdrop" onClick={dismissGuideModal}>
          <div className="modal-dialog" onClick={(e) => e.stopPropagation()}>
            <div className="modal-head">
              <h2>{t.guideModalTitle}</h2>
              <button
                type="button"
                className="modal-close"
                onClick={dismissGuideModal}
                disabled={isBusy}
                aria-label={t.closeModalAria}
              >
                ×
              </button>
            </div>

            <div className="modal-body">
              {modalError && (
                <div className="inline-banner error">
                  <span>{modalError}</span>
                </div>
              )}

              <div className="guide-sections">
                <div className="guide-row">
                  <strong>{t.guideItem1Title}</strong>
                  <p>{t.guideItem1Body}</p>
                </div>
                <div className="guide-row">
                  <strong>{t.guideItem2Title}</strong>
                  <p>{t.guideItem2Body}</p>
                </div>
                <div className="guide-row">
                  <strong>{t.guideItem3Title}</strong>
                  <p>{t.guideItem3Body}</p>
                </div>
              </div>

              <div className="about-meta-grid">
                <span className="meta-key">{t.metaVersionLabel}</span>
                <code className="tabular">v{dashboard.appVersion}</code>

                <span className="meta-key">{t.metaSourceLabel}</span>
                <div className="meta-creator-line">
                  <code title={OFFICIAL_GITHUB_REPO_URL}>{t.metaSourceValue}</code>
                  <a
                    href={OFFICIAL_GITHUB_REPO_URL}
                    target="_blank"
                    rel="noopener noreferrer"
                    className="btn-ghost meta-linkedin-link"
                    aria-label={t.officialGithubAria}
                    title={OFFICIAL_GITHUB_REPO_URL}
                    onClick={(e) => void handleOpenOfficialGithub(e)}
                    onAuxClick={(e) => {
                      if (e.button === 1) void handleOpenOfficialGithub(e);
                    }}
                  >
                    {t.verifyOnGithubAction} ↗
                  </a>
                </div>

                <span className="meta-key">{t.metaCreatorLabel}</span>
                <div className="meta-creator-line">
                  <code title={t.metaCreatorValue}>{t.metaCreatorValue}</code>
                  <a
                    href={CREATOR_LINKEDIN_URL}
                    target="_blank"
                    rel="noopener noreferrer"
                    className="btn-ghost meta-linkedin-link"
                    aria-label={t.metaLinkedinAria}
                    title={CREATOR_LINKEDIN_URL}
                    onClick={(e) => void handleOpenCreatorLinkedin(e)}
                    onAuxClick={(e) => {
                      if (e.button === 1) void handleOpenCreatorLinkedin(e);
                    }}
                  >
                    {t.followLinkedinAction} ↗
                  </a>
                </div>
              </div>

              <div className="about-security-block">
                <p className="about-security-note">{t.officialSourceSecurityNote}</p>
              </div>
            </div>

            <div className="modal-actions">
              {hasSpaces && (
                <button
                  type="button"
                  className="btn-secondary"
                  onClick={() => {
                    dismissGuideModal();
                    setShowOnboarding(true);
                  }}
                >
                  {t.showWelcomeGuide}
                </button>
              )}
              <button type="button" className="btn-primary" onClick={dismissGuideModal}>
                {t.gotItButton}
              </button>
            </div>
          </div>
        </div>
      )}

      {termsModalOpen && (
        <div
          className="modal-backdrop"
          onClick={termsGateRequired ? undefined : dismissTermsModal}
        >
          <div className="modal-dialog modal-lg" onClick={(e) => e.stopPropagation()}>
            <div className="modal-head">
              <div className="terms-head-title">
                <h2>{t.termsTitle}</h2>
                {!termsGateRequired && (
                  <span className="terms-badge-accepted tabular">
                    {t.termsAcceptedPill(dashboard.termsVersion)}
                  </span>
                )}
              </div>

              <div className="terms-header-tools">
                <div className="lang-switch" role="group" aria-label={t.languageSwitcherLabel}>
                  {LANGUAGE_OPTIONS.map((opt) => (
                    <button
                      key={opt.code}
                      type="button"
                      lang={opt.code}
                      className={uiLanguage === opt.code ? "lang-btn active" : "lang-btn"}
                      aria-pressed={uiLanguage === opt.code}
                      title={opt.ariaLabel}
                      onClick={() => handleSelectLanguage(opt.code)}
                    >
                      {opt.shortLabel}
                    </button>
                  ))}
                </div>
                {!termsGateRequired && (
                  <button
                    type="button"
                    className="modal-close"
                    onClick={dismissTermsModal}
                    disabled={acceptingTerms}
                    aria-label={t.closeModalAria}
                  >
                    ×
                  </button>
                )}
              </div>
            </div>

            <div className="modal-body terms-body">
              {termsGateRequired && notice?.kind === "error" && (
                <div className="inline-banner error">
                  <span>{notice.text}</span>
                </div>
              )}

              {modalError && (
                <div className="inline-banner error">
                  <span>{modalError}</span>
                </div>
              )}

              <p className="modal-copy">
                {termsGateRequired ? t.termsIntro : t.termsIntroAccepted}
              </p>

              <div className="terms-summary-block">
                <strong>{t.termsSummaryTitle}</strong>
                <ul className="terms-summary-list">
                  {t.termsSummaryBullets.map((item, idx) => (
                    <li key={idx}>{item}</li>
                  ))}
                </ul>
                <div className="terms-source-row">
                  <a
                    href={OFFICIAL_GITHUB_REPO_URL}
                    target="_blank"
                    rel="noopener noreferrer"
                    className="terms-source-link"
                    aria-label={t.officialGithubAria}
                    title={OFFICIAL_GITHUB_REPO_URL}
                    onClick={(e) => void handleOpenOfficialGithub(e)}
                    onAuxClick={(e) => {
                      if (e.button === 1) void handleOpenOfficialGithub(e);
                    }}
                  >
                    <IconGitHub />
                    <span>
                      {t.officialGithubLink}: {t.metaSourceValue}
                    </span>
                    <span className="credit-arrow" aria-hidden="true">
                      ↗
                    </span>
                  </a>
                </div>
              </div>

              <div className="terms-clauses-block">
                <h3 className="terms-clauses-heading">{t.termsFullClausesHeading}</h3>
                <div className="terms-clause">
                  <strong>{t.termsSection1Title}</strong>
                  <p>{t.termsSection1Body}</p>
                </div>
                <div className="terms-clause caution">
                  <strong>{t.termsSection2Title}</strong>
                  <p>{t.termsSection2Body}</p>
                </div>
                <div className="terms-clause">
                  <strong>{t.termsSection3Title}</strong>
                  <p>{t.termsSection3Body}</p>
                </div>
                <div className="terms-clause">
                  <strong>{t.termsSection4Title}</strong>
                  <p>{t.termsSection4Body}</p>
                </div>
              </div>
            </div>

            {termsGateRequired ? (
              <div className="modal-footer-stack">
                <label className="terms-agree-row">
                  <input
                    type="checkbox"
                    checked={termsChecked}
                    onChange={(e) => {
                      setTermsChecked(e.target.checked);
                      if (modalError) setModalError(null);
                    }}
                    disabled={acceptingTerms}
                  />
                  <span>{t.termsAgreeCheckboxLabel}</span>
                </label>

                <div className="modal-actions modal-actions-flush">
                  <button
                    type="button"
                    className="btn-secondary danger-hover"
                    onClick={handleDeclineTerms}
                    disabled={acceptingTerms}
                  >
                    {t.termsDeclineExitButton}
                  </button>
                  <button
                    type="button"
                    className="btn-primary"
                    onClick={handleAcceptTerms}
                    disabled={!termsChecked || acceptingTerms}
                  >
                    {acceptingTerms ? (
                      <>
                        <Spinner />
                        <span>{t.termsAgreeContinueButton}</span>
                      </>
                    ) : (
                      <>
                        <span>{t.termsAgreeContinueButton}</span>
                        <IconArrowUpRight />
                      </>
                    )}
                  </button>
                </div>
              </div>
            ) : (
              <div className="modal-actions">
                <button type="button" className="btn-primary" onClick={dismissTermsModal}>
                  {t.termsCloseButton}
                </button>
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
