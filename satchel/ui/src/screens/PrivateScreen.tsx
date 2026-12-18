// pep-dex: the three private-offer pages (create / take / mine) as one page
// with tabs, so the menu needs a single "Private offers" entry.

import { useState } from "react";
import { Box, Tab, Tabs } from "@mui/material";
import { useT } from "../i18n";
import PrivateCreateScreen from "./PrivateCreateScreen";
import PrivateReceiveScreen from "./PrivateReceiveScreen";
import PrivateSlipsScreen from "./PrivateSlipsScreen";

export type PrivateTab = "create" | "receive" | "mine";

export default function PrivateScreen({ initial = "create" }: { initial?: PrivateTab }) {
  const t = useT();
  const [tab, setTab] = useState<PrivateTab>(initial);
  return (
    <Box>
      <Tabs value={tab} onChange={(_, v) => setTab(v as PrivateTab)} centered sx={{ borderBottom: 1, borderColor: "divider" }}>
        <Tab value="create" label={t("nav.privateCreate")} />
        <Tab value="receive" label={t("nav.privateReceive")} />
        <Tab value="mine" label={t("nav.privateSlips")} />
      </Tabs>
      {tab === "create" && <PrivateCreateScreen />}
      {tab === "receive" && <PrivateReceiveScreen />}
      {tab === "mine" && <PrivateSlipsScreen />}
    </Box>
  );
}
