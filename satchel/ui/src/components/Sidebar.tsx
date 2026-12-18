import {
  Box,
  Drawer,
  IconButton,
  List,
  ListItemButton,
  ListItemIcon,
  ListItemText,
  TextField,
  Tooltip,
  Typography,
  useMediaQuery,
} from "@mui/material";
import { useTheme } from "@mui/material/styles";
import PushPinOutlinedIcon from "@mui/icons-material/PushPinOutlined";
import EditOutlinedIcon from "@mui/icons-material/EditOutlined";
import CheckIcon from "@mui/icons-material/Check";
import CloseIcon from "@mui/icons-material/Close";
import CampaignOutlinedIcon from "@mui/icons-material/CampaignOutlined";
import SwapHorizIcon from "@mui/icons-material/SwapHoriz";
import SensorsOutlinedIcon from "@mui/icons-material/SensorsOutlined";
import AccountBalanceWalletOutlinedIcon from "@mui/icons-material/AccountBalanceWalletOutlined";
import ContactsOutlinedIcon from "@mui/icons-material/ContactsOutlined";
import SettingsOutlinedIcon from "@mui/icons-material/SettingsOutlined";
import ChevronLeftIcon from "@mui/icons-material/ChevronLeft";
import ArrowUpwardIcon from "@mui/icons-material/ArrowUpward";
import CurrencyExchangeIcon from "@mui/icons-material/CurrencyExchange";
import LockPersonOutlinedIcon from "@mui/icons-material/LockPersonOutlined";
import HelpOutlineIcon from "@mui/icons-material/HelpOutlined";
import TuneIcon from "@mui/icons-material/Tune";
import ExpandLessIcon from "@mui/icons-material/ExpandLess";
import ExpandMoreIcon from "@mui/icons-material/ExpandMore";
import { useState, type ReactNode } from "react";
import StorefrontIcon from "@mui/icons-material/Storefront";
import { useT } from "../i18n";
import { useApp } from "../AppContext";
import { errMsg, renameMerchant } from "../api/tauri";
import { useUpdate } from "../update";
import { useDialogs } from "../ui/dialogs";
import Identicon from "./Identicon";
import { shortId } from "../identity";
import { C } from "../theme";
import logoUrl from "../assets/app-logo.png";

// Primary nav (UI_REQUIREMENTS): two venue groups — PUBLIC (the noticeboard +
// posting to it) and PRIVATE (bilateral off-market slips) — then Swaps (the
// ledger) and Wallets (balances) top-level below them. Coins is configuration →
// it lives under Settings, not here.
export type Route =
  | "swap"
  | "private"
  | "help"
  | "board"
  | "post-offer"
  | "private-create"
  | "private-slips"
  | "private-receive"
  | "swaps"
  | "relays"
  | "wallets"
  | "contacts"
  | "settings";

const WIDTH = 224;

interface NavDef {
  route: Route;
  labelKey: string;
  icon: ReactNode;
}
// pep-dex (simplified layout): the everyday actions first, then the expert
// pages folded under "Advanced", Help and Settings last.
const MAIN_ITEMS: NavDef[] = [
  { route: "swap", labelKey: "simple.navSwap", icon: <CurrencyExchangeIcon /> },
  { route: "post-offer", labelKey: "nav.postOffer", icon: <CampaignOutlinedIcon /> },
  { route: "private", labelKey: "simple.navPrivate", icon: <LockPersonOutlinedIcon /> },
  { route: "swaps", labelKey: "nav.swaps", icon: <SwapHorizIcon /> },
  { route: "wallets", labelKey: "nav.wallets", icon: <AccountBalanceWalletOutlinedIcon /> },
];
const ADVANCED_ITEMS: NavDef[] = [
  { route: "board", labelKey: "nav.corkboard", icon: <PushPinOutlinedIcon /> },
  { route: "relays", labelKey: "nav.relays", icon: <SensorsOutlinedIcon /> },
  { route: "contacts", labelKey: "nav.contacts", icon: <ContactsOutlinedIcon /> },
];

export default function Sidebar({
  route,
  onNavigate,
  open,
  onToggle,
}: {
  route: Route;
  onNavigate: (r: Route) => void;
  open: boolean;
  onToggle: () => void;
}) {
  const theme = useTheme();
  const narrow = useMediaQuery(theme.breakpoints.down("sm"));
  const t = useT();
  const { activeMerchant, activeId, identity, ready, boot, log } = useApp();
  const { version, showBadge, openDialog } = useUpdate();
  const { openMerchants } = useDialogs();

  const merchantLabel = activeMerchant?.label ?? (activeId ? activeId : t("header.noMerchant"));
  const merchantId = activeMerchant?.identity ?? identity ?? null;

  // Inline rename of the active merchant (UI-5): click the name to edit it in
  // place, no dialog. Only the label changes — id/identity/seed are immutable —
  // so it's safe even mid-swap. Renaming targets the active merchant only (the
  // one the sidebar shows); switching/other merchants stay in the manager.
  const renameId = activeMerchant?.id ?? null;
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState("");
  const [saving, setSaving] = useState(false);

  const startEdit = () => {
    setDraft(activeMerchant?.label ?? "");
    setEditing(true);
  };

  const saveEdit = async () => {
    const name = draft.trim();
    if (!renameId || !name || name === activeMerchant?.label) {
      setEditing(false);
      return;
    }
    setSaving(true);
    try {
      await renameMerchant(renameId, name);
      await boot();
      log(t("log.renamedMerchant", { name }));
      setEditing(false);
    } catch (e) {
      log(t("log.renameMerchantError", { err: errMsg(e) }));
    } finally {
      setSaving(false);
    }
  };

  // "Advanced" folds the expert pages; it opens by itself while one is shown.
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const advancedShown = advancedOpen || ADVANCED_ITEMS.some((n) => n.route === route);

  const go = (r: Route) => {
    onNavigate(r);
    if (narrow) onToggle();
  };

  const body = (
    <Box sx={{ display: "flex", flexDirection: "column", height: "100%", width: WIDTH }}>
      {/* Drawer header: branding + version (phoenix-style). */}
      <Box
        sx={{
          display: "flex",
          alignItems: "center",
          gap: 1.25,
          height: 64,
          px: 2,
          borderBottom: `1px solid ${C.line}`,
        }}
      >
        <Box
          component="img"
          src={logoUrl}
          alt={t("app.name")}
          sx={{ width: 52, height: 52, flex: "none", display: "block", transform: "translateY(-3px)" }}
        />
        {/* UI-8: bigger logo (46px) + the Montserrat wordmark Phoenix uses
            (20px/700), version smaller (10px). */}
        <Box sx={{ minWidth: 0, flex: 1, display: "flex", flexDirection: "column", justifyContent: "center" }}>
          <Typography
            sx={{
              fontFamily: '"Montserrat", system-ui, sans-serif',
              fontWeight: 700,
              fontSize: 20,
              lineHeight: 1.1,
              whiteSpace: "nowrap",
              color: "primary.main",
            }}
          >
            {t("app.name")}
          </Typography>
          {/* Version + update badge (phoenix AppUpdateService pattern): polls
              GitHub releases; an up-arrow shows when newer. Click → dialog. */}
          <Tooltip title={showBadge ? t("update.badgeTooltip") : t("update.versionTooltip")}>
            <Box
              onClick={openDialog}
              sx={{ display: "inline-flex", alignItems: "center", gap: 0.4, cursor: "pointer" }}
            >
              <Typography sx={{ fontSize: 10, lineHeight: 1.2, color: showBadge ? "primary.main" : "text.secondary" }}>
                v{version}
              </Typography>
              {showBadge && <ArrowUpwardIcon sx={{ fontSize: 13, color: "primary.main" }} />}
            </Box>
          </Tooltip>
        </Box>
        <IconButton size="small" onClick={onToggle} aria-label={t("header.collapseMenu")} sx={{ color: "text.secondary" }}>
          <ChevronLeftIcon fontSize="small" />
        </IconButton>
      </Box>

      {/* Active-merchant area (phoenix wallet-info analog): identicon + name +
          short identity, sitting between the logo header and the nav. Click
          opens the merchant manager. */}
      <Box
        onClick={openMerchants}
        sx={{
          display: "flex",
          flexDirection: "column",
          alignItems: "center",
          gap: 0.5,
          px: 2,
          py: 1.5,
          cursor: "pointer",
          borderBottom: `1px solid ${C.line}`,
          "&:hover": { bgcolor: "action.hover" },
        }}
      >
        {/* Active merchant's identicon (centered), click to manage/switch. */}
        {merchantId ? (
          <Identicon id={merchantId} size={34} />
        ) : (
          <StorefrontIcon sx={{ color: "text.secondary", fontSize: 28 }} />
        )}
        <Box sx={{ minWidth: 0, maxWidth: "100%", width: "100%", textAlign: "center" }}>
          {editing ? (
            // Inline edit box: stop the click bubbling so the surrounding box's
            // openMerchants doesn't fire. Enter saves, Esc cancels.
            <Box
              onClick={(e) => e.stopPropagation()}
              sx={{ display: "flex", alignItems: "center", gap: 0.25 }}
            >
              <TextField
                value={draft}
                autoFocus
                size="small"
                disabled={saving}
                placeholder={t("merchants.namePlaceholder")}
                onChange={(e) => setDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") void saveEdit();
                  else if (e.key === "Escape") setEditing(false);
                }}
                slotProps={{ htmlInput: { maxLength: 40, style: { textAlign: "center", fontWeight: 600, fontSize: 13, padding: "4px 6px" } } }}
                sx={{ flex: 1, minWidth: 0 }}
              />
              <IconButton size="small" disabled={saving} aria-label={t("common.save")} onClick={() => void saveEdit()}>
                <CheckIcon sx={{ fontSize: 16 }} />
              </IconButton>
              <IconButton size="small" disabled={saving} aria-label={t("common.cancel")} onClick={() => setEditing(false)}>
                <CloseIcon sx={{ fontSize: 16 }} />
              </IconButton>
            </Box>
          ) : (
            // Outer box centers the inner group in the full width. The inner box
            // shrinks to the name's width (the pencil is out of flow), so the name
            // ends up centered; the pencil is anchored to the name's right edge
            // (left: 100%) so it sits right next to it without shifting centering.
            <Box sx={{ width: "100%", display: "flex", justifyContent: "center", "&:hover .renamePencil": { opacity: 1 } }}>
              <Box sx={{ position: "relative", display: "inline-flex", alignItems: "center", maxWidth: "100%" }}>
                <Typography
                  noWrap
                  onClick={renameId ? (e) => { e.stopPropagation(); startEdit(); } : undefined}
                  sx={{ fontWeight: 600, fontSize: 13, maxWidth: "100%", cursor: renameId ? "text" : "inherit" }}
                >
                  {merchantLabel}
                </Typography>
                {renameId && (
                  <Tooltip title={t("merchants.rename")}>
                    <IconButton
                      size="small"
                      className="renamePencil"
                      aria-label={t("merchants.rename")}
                      onClick={(e) => { e.stopPropagation(); startEdit(); }}
                      sx={{ position: "absolute", left: "100%", top: "50%", transform: "translateY(-50%)", ml: 0.25, p: 0.25, opacity: 0, transition: "opacity 0.15s", color: "text.disabled", "&:hover": { color: "primary.main" } }}
                    >
                      <EditOutlinedIcon sx={{ fontSize: 14 }} />
                    </IconButton>
                  </Tooltip>
                )}
              </Box>
            </Box>
          )}
          <Typography noWrap sx={{ fontSize: 11, color: "text.secondary", fontFamily: C.mono }}>
            {ready && merchantId ? shortId(merchantId) : t("header.noMerchant")}
          </Typography>
        </Box>
      </Box>

      {/* Primary nav (pep-dex simplified): everyday actions, then Advanced. */}
      <List sx={{ px: 1, pt: 1, flex: 1 }}>
        {MAIN_ITEMS.map((n) => (
          <NavRow key={n.route} label={t(n.labelKey)} icon={n.icon} active={route === n.route} onClick={() => go(n.route)} />
        ))}
        <Box sx={{ height: 8 }} />
        <NavRow
          label={t("simple.navAdvanced")}
          icon={<TuneIcon />}
          active={false}
          onClick={() => setAdvancedOpen((v) => !v)}
          trailing={advancedShown ? <ExpandLessIcon fontSize="small" /> : <ExpandMoreIcon fontSize="small" />}
        />
        {advancedShown &&
          ADVANCED_ITEMS.map((n) => (
            <NavRow key={n.route} label={t(n.labelKey)} icon={n.icon} active={route === n.route} nested onClick={() => go(n.route)} />
          ))}
      </List>

      {/* Footer: Settings (Coins, theme, version, network). */}
      <Box sx={{ px: 1, pb: 1, borderTop: `1px solid ${C.line}`, pt: 0.5 }}>
        <NavRow
          label={t("simple.navHelp")}
          icon={<HelpOutlineIcon />}
          active={route === "help"}
          onClick={() => go("help")}
        />
        <NavRow
          label={t("nav.settings")}
          icon={<SettingsOutlinedIcon />}
          active={route === "settings"}
          onClick={() => go("settings")}
        />
      </Box>
    </Box>
  );

  // Narrow windows: overlay drawer (phoenix `over` mode). Desktop: in-flow,
  // width-collapsible rail (phoenix `side` mode) so content reflows.
  if (narrow) {
    return (
      <Drawer variant="temporary" open={open} onClose={onToggle} ModalProps={{ keepMounted: true }}>
        {body}
      </Drawer>
    );
  }

  return (
    <Box
      component="nav"
      sx={{
        width: open ? WIDTH : 0,
        flexShrink: 0,
        overflow: "hidden",
        transition: theme.transitions.create("width", { duration: theme.transitions.duration.shorter }),
        bgcolor: "background.paper",
        borderRight: open ? `1px solid ${C.line}` : "none",
      }}
    >
      {body}
    </Box>
  );
}



function NavRow({
  label,
  icon,
  active,
  nested,
  onClick,
  trailing,
}: {
  label: string;
  icon: ReactNode;
  active: boolean;
  nested?: boolean;
  onClick: () => void;
  trailing?: ReactNode;
}) {
  return (
    <ListItemButton
      selected={active}
      onClick={onClick}
      sx={{
        borderRadius: 1.5,
        mb: 0.5,
        pl: nested ? 2.5 : 1.5,
        "&.Mui-selected": { bgcolor: "action.selected" },
        "&.Mui-selected .MuiListItemIcon-root": { color: "primary.main" },
      }}
    >
      <ListItemIcon sx={{ minWidth: 34, color: active ? "primary.main" : "text.secondary" }}>
        {icon}
      </ListItemIcon>
      <ListItemText
        primary={label}
        slotProps={{
          primary: {
            sx: { fontWeight: active ? 600 : 500 },
            color: active ? "text.primary" : "text.secondary",
            noWrap: true,
          },
        }}
      />
      {trailing && <Box sx={{ color: "text.secondary", display: "flex" }}>{trailing}</Box>}
    </ListItemButton>
  );
}
