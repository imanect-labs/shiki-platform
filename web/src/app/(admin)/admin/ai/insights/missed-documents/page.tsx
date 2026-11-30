import type { Metadata } from "next";

import { InsightsMissedDocsView } from "@/components/admin/insights/missed-docs-view";

export const metadata: Metadata = { title: "見つからなかった文書" };

export default function Page() {
  return <InsightsMissedDocsView />;
}
