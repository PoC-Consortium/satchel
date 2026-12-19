import { Chip, Tooltip } from "@mui/material";
import { useT } from "../i18n";

// Marks a coin that comes from a coin pack the user dropped in (not one
// shipped with the build): its definition is vouched for by the user alone.
export default function UnofficialChip() {
  const t = useT();
  return (
    <Tooltip title={t("coins.unofficialTip")}>
      <Chip
        size="small"
        variant="outlined"
        label={t("coins.unofficial")}
        color="warning"
        sx={{ height: 20, fontSize: 11, cursor: "help" }}
      />
    </Tooltip>
  );
}
