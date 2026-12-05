import type { Metadata } from "next";

import { WorkflowSettingsView } from "@/components/admin/workflow-settings-view";

export const metadata: Metadata = { title: "ワークフローの設定" };

export default function Page() {
  return <WorkflowSettingsView />;
}
