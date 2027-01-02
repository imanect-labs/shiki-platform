import type { Metadata } from "next";

import { DevicesView } from "@/components/admin/devices-view";

export const metadata: Metadata = { title: "登録した PC" };

export default function Page() {
  return <DevicesView />;
}
