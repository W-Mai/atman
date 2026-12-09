import type { FlowMapView } from "./flow-map.ts";
import type { FlowHubConnection } from "./FlowHub.svelte";
import type { FlowOverview, OverviewView } from "./flow-overview.ts";
import type { ApprovalActivity, ApprovalView } from "./approval-activity.ts";
import type { ActivityView, ExecutionActivity } from "./execution-activity.ts";
import type { UsageObservation } from "./work-usage.ts";
import type { LogObservation } from "./work-log.ts";
import type { InteractionActivity, InteractionView } from "./interaction-activity.ts";

import type { FlowClient } from "../src/index.ts";

export type WorkbenchElements = {
  shell: HTMLElement;
  sidebarToggle: HTMLButtonElement;
  connectionState: HTMLElement;
  sidebar: HTMLElement;
  sessions: HTMLElement;
  search: HTMLInputElement;
  showSessionTitle: (title: string, project?: string | null) => void;
  tabs: HTMLElement;
  content: HTMLElement;
  composer: HTMLElement;
  status: HTMLElement;
  hostButton?: HTMLButtonElement;
  disconnectButton: HTMLButtonElement;
  settingsButton: HTMLButtonElement;
  devicesButton: HTMLButtonElement;
  indexedHistoryButton: HTMLButtonElement;
  forkStatusButton: HTMLButtonElement;
  newProjectButton: HTMLButtonElement;
  refreshButton: HTMLButtonElement;
  presentFlowMap: (view: FlowMapView | undefined) => void;
  presentFlowHub: (connection: FlowHubConnection | undefined) => void;
  showConversationTarget: (target: HTMLElement) => Promise<void>;
  presentOverview: (view: OverviewView | undefined) => void;
  bindOverviewActions: (actions: Pick<FlowOverview, "refresh" | "visible">) => void;
  /** `stop`: the daemon offers the terminal stop control (operator tokens only). */
  presentTerminals: (flow: FlowClient | undefined, stop?: boolean) => void;
  presentActivity: (view: ActivityView | undefined) => void;
  presentUsage: (observation: UsageObservation | undefined) => void;
  presentLogs: (observation: LogObservation | undefined) => void;
  openApprovals: (view: ApprovalView, trigger: HTMLButtonElement) => void;
  openApprovalQueue: (view: ApprovalView) => void;
  presentApprovals: (view: ApprovalView | undefined) => void;
  bindApprovalActions: (actions: Pick<ApprovalActivity, "refresh" | "review" | "dismiss" | "issue" | "denyAll" | "check" | "dismissPending">) => void;
  presentInteractions: (view: InteractionView | undefined) => void;
  bindInteractionActions: (actions: Pick<InteractionActivity, "refresh" | "check" | "dismissUnknown" | "issue"> & Partial<Pick<InteractionActivity, "startCompact">>) => void;
  bindActivityActions: (actions: Pick<ExecutionActivity, "refresh" | "issue" | "retry">) => void;
};
