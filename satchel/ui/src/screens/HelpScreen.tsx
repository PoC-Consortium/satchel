// pep-dex: "How does a swap work?" — four plain steps plus the questions
// newcomers ask, so nobody needs outside docs to get started.

import { Accordion, AccordionDetails, AccordionSummary, Box, Card, CardContent, Typography } from "@mui/material";
import ExpandMoreIcon from "@mui/icons-material/ExpandMore";
import SearchIcon from "@mui/icons-material/Search";
import LockOutlinedIcon from "@mui/icons-material/LockOutlined";
import SwapHorizIcon from "@mui/icons-material/SwapHoriz";
import CheckCircleOutlineIcon from "@mui/icons-material/CheckCircleOutlined";
import { useT } from "../i18n";

const STEPS = [
  { icon: <SearchIcon />, key: "1" },
  { icon: <LockOutlinedIcon />, key: "2" },
  { icon: <SwapHorizIcon />, key: "3" },
  { icon: <CheckCircleOutlineIcon />, key: "4" },
];
const FAQ = ["safe", "time", "off", "fees", "custody", "words"];

export default function HelpScreen() {
  const t = useT();
  return (
    <Box sx={{ p: { xs: 2, sm: 4 }, maxWidth: 760, mx: "auto", display: "flex", flexDirection: "column", gap: 2.5 }}>
      <Box>
        <Typography variant="h5" sx={{ fontWeight: 700 }}>
          {t("help.title")}
        </Typography>
        <Typography sx={{ color: "text.secondary", mt: 0.5 }}>{t("help.intro")}</Typography>
      </Box>
      <Box sx={{ display: "grid", gridTemplateColumns: { xs: "1fr", sm: "repeat(2, minmax(0, 1fr))" }, gap: 1.5 }}>
        {STEPS.map((s, i) => (
          <Card key={s.key} variant="outlined" sx={{ borderRadius: 3 }}>
            <CardContent sx={{ display: "flex", gap: 1.5 }}>
              <Box sx={{ color: "primary.main", mt: 0.25 }}>{s.icon}</Box>
              <Box>
                <Typography sx={{ fontWeight: 700 }}>
                  {i + 1}. {t(`help.step${s.key}Title`)}
                </Typography>
                <Typography sx={{ color: "text.secondary", fontSize: 14, mt: 0.5 }}>{t(`help.step${s.key}Body`)}</Typography>
              </Box>
            </CardContent>
          </Card>
        ))}
      </Box>
      <Typography sx={{ fontWeight: 700, mt: 1 }}>{t("help.faqTitle")}</Typography>
      <Box>
        {FAQ.map((k) => (
          <Accordion key={k} disableGutters variant="outlined">
            <AccordionSummary expandIcon={<ExpandMoreIcon />}>
              <Typography sx={{ fontWeight: 600 }}>{t(`help.q.${k}`)}</Typography>
            </AccordionSummary>
            <AccordionDetails>
              <Typography sx={{ color: "text.secondary", fontSize: 14.5 }}>{t(`help.a.${k}`)}</Typography>
            </AccordionDetails>
          </Accordion>
        ))}
      </Box>
    </Box>
  );
}
