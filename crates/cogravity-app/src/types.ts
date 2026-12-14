import type { CommandErrorPayload } from "./errors.ts";

export interface DetectedAccount {
  email: string | null;
  signedIn: boolean;
  tokenExpired: boolean;
}

export interface MainAccountView {
  email: string | null;
  signedIn: boolean;
  running: boolean;
}

export interface SpaceThemePreset {
  id: string;
  label: string;
  badgeColor: string;
  hubSurfaceColor: string;
}

export type DuplicateAccountOwner =
  | { kind: "primary" }
  | { kind: "space"; id: string; name: string };

export interface SpaceView {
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
  duplicateAccount: DuplicateAccountOwner | null;
  sandboxPath: string;
}

export interface DashboardState {
  appVersion: string;
  portableMode: boolean;
  uiLanguage: string;
  termsAccepted: boolean;
  termsVersion: number;
  creatorLinkedinUrl: string;
  officialGithubUrl: string;
  antigravityFound: boolean;
  antigravityPath: string | null;
  spacesRoot: string;
  mainAccount: MainAccountView;
  themes: SpaceThemePreset[];
  spaces: SpaceView[];
  lastLaunchError: CommandErrorPayload | null;
}

export type BusyKind =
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

export interface BusyAction {
  id: string;
  kind: BusyKind;
}
