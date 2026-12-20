import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Alert,
  Box,
  Button,
  Chip,
  Dialog,
  DialogContent,
  DialogTitle,
  LinearProgress,
  Stack,
  Tooltip,
  Typography,
} from "@mui/material";
import { useApp } from "../AppContext";
import { usePrefs } from "../prefs";
import { useT } from "../i18n";
import { composeCoinUrl, errMsg, getCoinIcon, listCoinTemplates, rpc, saveCoin } from "../api/tauri";
import CoinGlyph from "../components/CoinGlyph";
import UnofficialChip from "../components/UnofficialChip";
import CoinSetup from "./CoinSetup";
import { C } from "../theme";
import type { CoinInfo, CoinTemplate, NetConnDefaults } from "../api/types";

// A swap needs two chains, so two live coins is the bar for trading — the
// progress bar tracks toward it. It is NOT a gate here (#119): the wizard is a
// first-run nudge, and Continue/Later always proceeds.
const MIN_COINS = 2;

// First-run coin-setup dialog: shown once (onboarded flag), after the merchant
// + seed steps. Lists every coin the engine supports (from listcoins) joined
// with the connection templates (coin packs); picking one opens the structured
// CoinSetup pre-filled from its template. A template whose coin the engine
// doesn't know is shown as unsupported. Unlike the old hard coin wall, this
// never blocks: you can set up two coins now or click "Later" and do it in
// Settings › Coins — trading is gated per-action, not by this dialog.
export default function CoinWizard({ onDone }: { onDone: () => void | Promise<void> }) {
  const { coins, refreshCoins } = useApp();
  const t = useT();
  // Expert option: the template list follows it (every shipped coin when on).
  const allCoins = usePrefs().prefs.all_coins;
  const [templates, setTemplates] = useState<CoinTemplate[]>([]);
  const [icons, setIcons] = useState<Record<string, string>>({});
  const [setupCoin, setSetupCoin] = useState<{ coin: CoinInfo; template?: NetConnDefaults } | null>(null);

  const loadTemplates = useCallback(async () => {
    try {
      const r = await listCoinTemplates();
      setTemplates(r.coins);
      // Fetch icons for templated coins (data: URLs); ignore failures.
      for (const c of r.coins.filter((x) => x.has_icon)) {
        getCoinIcon(c.coin_id)
          .then((url) => url && setIcons((m) => ({ ...m, [c.coin_id]: url })))
          .catch(() => {});
      }
    } catch {
      /* no templates — the engine coins still render with bare defaults */
    }
    // allCoins: the backend reads it, so a flip must re-run the load.
  }, [allCoins]);

  useEffect(() => {
    void loadTemplates();
    void refreshCoins();
  }, [loadTemplates, refreshCoins]);

  const tplOf = useCallback(
    (id: string) => templates.find((x) => x.coin_id === id),
    [templates],
  );

  const liveCount = useMemo(
    () => coins.filter((c) => c.configured && c.status === "ok").length,
    [coins],
  );

  // Engine-supported coins (from listcoins) + any template coin the engine
  // doesn't know (shown disabled as "unsupported by this engine").
  const supportedIds = new Set(coins.map((c) => c.id));
  const unsupported = templates.filter((tpl) => !supportedIds.has(tpl.coin_id));

  const onSaved = async () => {
    await refreshCoins();
  };

  // One click instead of a setup per coin: every coin that is not connected
  // yet and ships public Electrum servers is connected nodeless (wallet on the
  // Pact seed). Each one is genesis-checked first, exactly as the per-coin
  // setup does; a coin that fails is left alone and named.
  const connectable = coins.filter((c) => !c.configured && (tplOf(c.id)?.defaults.electrum?.length ?? 0) > 0);
  const [connecting, setConnecting] = useState(false);
  const [connectErr, setConnectErr] = useState("");
  const connectAll = async () => {
    setConnecting(true);
    setConnectErr("");
    const failed: string[] = [];
    // Check every coin while the engine is up, then save: each save restarts
    // the engine to apply the new backend.
    const good: { id: string; conn: { funding_wallet: string; extra_backends: string[] } }[] = [];
    for (const c of connectable) {
      const conn = { funding_wallet: "pact-seed", extra_backends: tplOf(c.id)?.defaults.electrum ?? [] };
      try {
        await rpc("validatecoin", [c.id, await composeCoinUrl(c.id, conn)]);
        good.push({ id: c.id, conn });
      } catch (e) {
        failed.push(`${c.symbol}: ${errMsg(e)}`);
      }
    }
    for (const g of good) {
      try {
        await saveCoin(g.id, g.conn, null);
      } catch (e) {
        failed.push(`${g.id}: ${errMsg(e)}`);
      }
    }
    await refreshCoins();
    if (failed.length) setConnectErr(t("coinWizard.connectAllFailed", { coins: failed.join("; ") }));
    setConnecting(false);
  };

  return (
    <Dialog open maxWidth="sm" fullWidth>
      <DialogTitle>{t("coinWizard.title")}</DialogTitle>
      <DialogContent>
        <Typography sx={{ color: "text.secondary", fontSize: 13, mb: 2 }}>
          {t("coinWizard.intro")}
        </Typography>

        <Box sx={{ mb: 2 }}>
          <Box sx={{ display: "flex", alignItems: "center", gap: 1, mb: 0.5 }}>
            <Typography sx={{ fontSize: 12, color: "text.secondary" }}>
              {t("coinWizard.progress", { count: Math.min(liveCount, MIN_COINS), min: MIN_COINS })}
            </Typography>
          </Box>
          <LinearProgress
            variant="determinate"
            value={Math.min(100, (liveCount / MIN_COINS) * 100)}
            sx={{ height: 6, borderRadius: 3 }}
          />
        </Box>

        {connectable.length > 0 && (
          <Box sx={{ mb: 2, display: "flex", alignItems: "center", gap: 1.5, flexWrap: "wrap" }}>
            <Button variant="outlined" disabled={connecting} onClick={() => void connectAll()}>
              {t("coinWizard.connectAll")}
            </Button>
            <Typography sx={{ fontSize: 12, color: "text.secondary", flex: "1 1 200px" }}>
              {t("coinWizard.connectAllHint")}
            </Typography>
          </Box>
        )}
        {connectErr && (
          <Alert icon={false} variant="outlined" severity="warning" sx={{ mb: 2, wordBreak: "break-word" }}>
            {connectErr}
          </Alert>
        )}

        <Stack spacing={1}>
          {coins.map((c) => (
            <CoinRow
              key={c.id}
              coin={c}
              iconUrl={icons[c.id]}
              onSetup={() => setSetupCoin({ coin: c, template: tplOf(c.id)?.defaults })}
            />
          ))}
          {unsupported.map((tpl) => (
            <UnsupportedRow key={tpl.coin_id} tpl={tpl} iconUrl={icons[tpl.coin_id]} />
          ))}
        </Stack>
      </DialogContent>
      <Box sx={{ display: "flex", alignItems: "center", px: 3, pb: 2, pt: 1, gap: 1 }}>
        <Box sx={{ flex: 1 }} />
        {/* Continue is ALWAYS enabled — coin setup is a first-run nudge, not a
            wall (#119). With fewer than two live coins the primary reads "Later"
            (proceed now, set up in Settings › Coins); once two are live it reads
            as the confident "you're ready to trade" Continue. */}
        <Button variant="contained" onClick={() => void onDone()}>
          {liveCount >= MIN_COINS ? t("coinWizard.continue") : t("common.later")}
        </Button>
      </Box>

      {setupCoin && (
        <CoinSetup
          coin={setupCoin.coin}
          saved={undefined}
          template={setupCoin.template}
          onClose={() => setSetupCoin(null)}
          onSaved={onSaved}
        />
      )}
    </Dialog>
  );
}

function CoinRow({
  coin,
  iconUrl,
  onSetup,
}: {
  coin: CoinInfo;
  iconUrl?: string;
  onSetup: () => void;
}) {
  const t = useT();
  const live = coin.configured && coin.status === "ok";
  return (
    <Box
      sx={{
        display: "flex",
        alignItems: "center",
        gap: 1.5,
        p: 1.25,
        border: "1px solid",
        borderColor: live ? C.goodTintBorder : "divider",
        borderRadius: 1.5,
      }}
    >
      <CoinGlyph coin={coin} configured={coin.configured} iconUrl={iconUrl} />
      <Box sx={{ minWidth: 0 }}>
        <Typography sx={{ fontSize: 14, fontWeight: 600 }}>{coin.display_name}</Typography>
        <Typography sx={{ color: "text.secondary", fontFamily: C.mono, fontSize: 12 }}>
          {coin.symbol}
        </Typography>
      </Box>
      {coin.official === false && <UnofficialChip />}
      <Box sx={{ ml: "auto", display: "flex", alignItems: "center", gap: 1 }}>
        {live ? (
          <Chip
            size="small"
            variant="outlined"
            label={t("coinWizard.live")}
            sx={{ height: 24, color: C.good, borderColor: C.goodTintBorder, bgcolor: C.goodTintBg }}
          />
        ) : coin.configured && coin.status && coin.status !== "ok" ? (
          <Tooltip title={coin.status}>
            <Chip
              size="small"
              variant="outlined"
              label={t("coinWizard.nodeDown")}
              sx={{ height: 24, color: C.bad, borderColor: C.badTintBorder, bgcolor: C.badTintBg, cursor: "help" }}
            />
          </Tooltip>
        ) : null}
        <Button size="small" variant={live ? "outlined" : "contained"} color={live ? "inherit" : "primary"} onClick={onSetup}>
          {coin.configured ? t("coins.editConnection") : t("coins.setUp")}
        </Button>
      </Box>
    </Box>
  );
}

function UnsupportedRow({ tpl, iconUrl }: { tpl: CoinTemplate; iconUrl?: string }) {
  const t = useT();
  return (
    <Tooltip title={t("coins.unsupportedByEngineTip")}>
      <Box
        sx={{
          display: "flex",
          alignItems: "center",
          gap: 1.5,
          p: 1.25,
          border: "1px solid",
          borderColor: "divider",
          borderRadius: 1.5,
          opacity: 0.5,
          cursor: "help",
        }}
      >
        <CoinGlyph coin={{ id: tpl.coin_id, symbol: tpl.symbol }} iconUrl={iconUrl} />
        <Box sx={{ minWidth: 0 }}>
          <Typography sx={{ fontSize: 14, fontWeight: 600 }}>{tpl.display_name}</Typography>
          <Typography sx={{ color: "text.secondary", fontFamily: C.mono, fontSize: 12 }}>
            {tpl.symbol}
          </Typography>
        </Box>
        <Chip
          size="small"
          variant="outlined"
          label={t("coins.unsupportedByEngine")}
          sx={{ height: 24, ml: "auto", color: "text.secondary" }}
        />
      </Box>
    </Tooltip>
  );
}
