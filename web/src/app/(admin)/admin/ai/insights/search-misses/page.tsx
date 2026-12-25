import type { Metadata } from "next";

import { InsightsSearchMissesView } from "@/components/admin/insights/search-misses-view";

export const metadata: Metadata = { title: "検索の取りこぼし" };

export default function Page() {
  return <InsightsSearchMissesView />;
}
