// pep-dex: the newcomer start page — "Tauschen". One question ("what do you
// give, what do you want?") and the matching offers from the marketplace,
// best rate first, each with a single "Take" button. Offers are fixed-size
// atomic-swap adverts (they can't be split), so the page shows the ones that
// exist and, when none fits, sends you to post your own. The full order book
// stays available as the expert view (Advanced ▸ Marketplace).
//
// Swap logic stays in pactd: this page only reads `boardlistoffers` and calls
// `boardtake` / `boardrevoke` through the same confirm flow as the board.

import { useCallback, useEffect, useMemo, useState } from "react";
import { Alert, Box, Button, Card, CardContent, IconButton, MenuItem, Skeleton, TextField, Tooltip, Typography } from "@mui/material";
import SwapVertIcon from "@mui/icons-material/SwapVert";
import AddIcon from "@mui/icons-material/Add";
import { useApp } from "../AppContext";
import { useT } from "../i18n";
import { useNavigate } from "../ui/nav";
import { useTakeConfirm } from "../hooks/useTakeConfirm";
import { errMsg, rpc } from "../api/tauri";
import { fmtBare, fmtPrice, offerProtocols, offerState, parseAmount, sanitizeAmountInput } from "../format";
import CoinGlyph from "../components/CoinGlyph";
import { C } from "../theme";
import type { Offer } from "../api/types";

const GIVE_KEY = "pepdex.swap.give";
const GET_KEY = "pepdex.swap.get";
const load = (k: string) => {
  try {
    return localStorage.getItem(k) || "";
  } catch {
    return "";
  }
};
const save = (k: string, v: string) => {
  try {
    localStorage.setItem(k, v);
  } catch {
    /* per-viewer convenience only */
  }
};

export default function SwapScreen() {
  const { coins, identity, info, swaps, symOf, log, refreshSwaps, boardNonce } = useApp();
  const t = useT();
  const navigate = useNavigate();
  const confirmTake = useTakeConfirm();
  const configured = useMemo(() => coins.filter((c) => c.configured), [coins]);

  const [give, setGive] = useState(() => load(GIVE_KEY));
  const [get, setGet] = useState(() => load(GET_KEY));
  const [budget, setBudget] = useState("");
  const [offers, setOffers] = useState<Offer[] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [took, setTook] = useState<Set<string>>(new Set());

  // Sensible defaults: give PEP, get the first other coin it can swap with.
  useEffect(() => {
    if (configured.length < 2) return;
    const ids = configured.map((c) => c.id);
    let g = ids.includes(give) ? give : ids.includes("pep") ? "pep" : ids[0];
    let w = ids.includes(get) && get !== g ? get : ids.find((x) => x !== g) ?? "";
    const caps = (id: string) => configured.find((c) => c.id === id)?.capabilities;
    if (!offerProtocols(caps(g), caps(w)).preferred) {
      w = ids.find((x) => x !== g && offerProtocols(caps(g), caps(x)).preferred) ?? w;
    }
    if (g === w) g = ids.find((x) => x !== w) ?? g;
    if (g !== give) setGive(g);
    if (w !== get) setGet(w);
  }, [configured, give, get]);

  const loadOffers = useCallback(async () => {
    try {
      const r = await rpc<{ offers?: Offer[] }>("boardlistoffers");
      setOffers(r.offers ?? []);
      setErr(null);
    } catch (e) {
      setErr(errMsg(e));
      setOffers([]);
    }
  }, []);
  useEffect(() => {
    void loadOffers();
    const id = setInterval(() => void loadOffers(), 6000);
    return () => clearInterval(id);
  }, [loadOffers, boardNonce]);

  const mySwapIds = useMemo(() => new Set(swaps.map((s) => s.swap_id)), [swaps]);
  const wireOk = (o: Offer) => (o.body.wire ?? 1) === (info?.wire_epochs?.[o.body.protocol ?? ""] ?? 1);
  const live = (id: string) => coins.find((c) => c.id === id)?.status === "ok";
  const budgetSat = Math.round(parseAmount(budget) * 1e8);

  // From the taker's side: you GIVE what the maker wants (get_*) and GET what
  // the maker gives (give_*). Best rate = most received per unit given.
  const matching = useMemo(() => {
    if (!offers) return [];
    return offers
      .filter((o) => o.from !== identity && !took.has(o.swap_id))
      .filter((o) => offerState(o, mySwapIds) === "open" && wireOk(o))
      .filter((o) => o.body.get_asset === give && o.body.give_asset === get)
      .filter((o) => !(budgetSat > 0) || o.body.get_amount <= budgetSat)
      .sort((a, b) => b.body.give_amount / b.body.get_amount - a.body.give_amount / a.body.get_amount);
    // wireOk reads `info`, which is stable per session.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [offers, identity, took, mySwapIds, give, get, budgetSat]);

  const mine = useMemo(
    () => (offers ?? []).filter((o) => o.from === identity && offerState(o, mySwapIds) === "open"),
    [offers, identity, mySwapIds],
  );

  const flip = () => {
    setGive(get);
    setGet(give);
    save(GIVE_KEY, get);
    save(GET_KEY, give);
  };

  async function take(o: Offer) {
    const ok = await confirmTake(o.body, { from: o.from });
    if (!ok) return;
    setTook((s) => new Set(s).add(o.swap_id));
    try {
      await rpc("boardtake", [o.swap_id]);
      log(t("log.tookOffer", { id: o.swap_id }));
      void refreshSwaps();
    } catch (e) {
      log(t("log.takeError", { err: errMsg(e) }));
      setTook((s) => {
        const n = new Set(s);
        n.delete(o.swap_id);
        return n;
      });
    }
  }

  async function withdraw(o: Offer) {
    try {
      await rpc("boardrevoke", [o.swap_id]);
      log(t("log.offerWithdrawn", { id: o.swap_id }));
      void loadOffers();
    } catch (e) {
      log(t("log.withdrawError", { err: errMsg(e) }));
    }
  }

  if (configured.length < 2) {
    return (
      <Box sx={{ p: 4, maxWidth: 560, mx: "auto" }}>
        <Alert severity="info">{t("simple.needCoins")}</Alert>
        <Button sx={{ mt: 2 }} variant="contained" onClick={() => navigate("settings", "coins")}>
          {t("simple.openCoins")}
        </Button>
      </Box>
    );
  }

  const coinSelect = (value: string, onChange: (v: string) => void, label: string, exclude: string) => (
    <TextField
      select
      size="medium"
      label={label}
      value={value}
      onChange={(e) => onChange(e.target.value)}
      sx={{ minWidth: 180 }}
    >
      {configured
        .filter((c) => c.id !== exclude)
        .map((c) => (
          <MenuItem key={c.id} value={c.id}>
            <Box sx={{ display: "flex", alignItems: "center", gap: 1 }}>
              <Box sx={{ transform: "scale(0.7)", transformOrigin: "left center", width: 30, height: 30 }}>
                <CoinGlyph coin={c} />
              </Box>
              {c.display_name} ({c.symbol})
            </Box>
          </MenuItem>
        ))}
    </TextField>
  );

  return (
    <Box sx={{ p: { xs: 2, sm: 4 }, maxWidth: 720, mx: "auto", display: "flex", flexDirection: "column", gap: 2.5 }}>
      <Box>
        <Typography variant="h5" sx={{ fontWeight: 700 }}>
          {t("simple.title")}
        </Typography>
        <Typography sx={{ color: "text.secondary", mt: 0.5 }}>{t("simple.subtitle")}</Typography>
      </Box>

      <Card variant="outlined" sx={{ borderRadius: 3 }}>
        <CardContent sx={{ display: "flex", flexDirection: "column", gap: 2 }}>
          <Box sx={{ display: "flex", alignItems: "center", gap: 1.5, flexWrap: "wrap" }}>
            {coinSelect(give, (v) => { setGive(v); save(GIVE_KEY, v); }, t("simple.iGive"), get)}
            <Tooltip title={t("simple.flip")}>
              <IconButton onClick={flip} aria-label={t("simple.flip")} sx={{ bgcolor: "primary.main", color: "primary.contrastText", "&:hover": { bgcolor: "primary.dark" } }}>
                <SwapVertIcon sx={{ transform: "rotate(90deg)" }} />
              </IconButton>
            </Tooltip>
            {coinSelect(get, (v) => { setGet(v); save(GET_KEY, v); }, t("simple.iGet"), give)}
          </Box>
          <TextField
            label={t("simple.budget", { sym: symOf(give) })}
            helperText={t("simple.budgetHint")}
            value={budget}
            onChange={(e) => setBudget(sanitizeAmountInput(e.target.value))}
            inputMode="decimal"
            autoComplete="off"
            sx={{ maxWidth: 380 }}
          />
        </CardContent>
      </Card>

      {(!live(give) || !live(get)) && <Alert severity="warning">{t("makeOffer.legDown")}</Alert>}
      {err && <Alert severity="warning">{t("simple.marketUnreachable")}</Alert>}

      <Typography sx={{ fontWeight: 600 }}>{t("simple.offersTitle", { give: symOf(give), get: symOf(get) })}</Typography>

      {offers === null ? (
        <Skeleton variant="rounded" height={88} />
      ) : matching.length === 0 ? (
        <Card variant="outlined" sx={{ borderRadius: 3, borderStyle: "dashed" }}>
          <CardContent sx={{ display: "flex", flexDirection: "column", gap: 1.5, alignItems: "flex-start" }}>
            <Typography>{t("simple.none", { give: symOf(give), get: symOf(get) })}</Typography>
            <Button variant="contained" startIcon={<AddIcon />} onClick={() => navigate("post-offer")}>
              {t("simple.postOwn")}
            </Button>
          </CardContent>
        </Card>
      ) : (
        <Box sx={{ display: "flex", flexDirection: "column", gap: 1.25 }}>
          {matching.map((o, i) => {
            const youGive = o.body.get_amount;
            const youGet = o.body.give_amount;
            return (
              <Card key={o.swap_id} variant="outlined" sx={{ borderRadius: 3, borderColor: i === 0 ? "primary.main" : undefined }}>
                <CardContent sx={{ display: "flex", alignItems: "center", gap: 2, flexWrap: "wrap", py: "14px !important" }}>
                  <Box sx={{ flex: "1 1 260px", minWidth: 0 }}>
                    {i === 0 && (
                      <Typography sx={{ fontSize: 12, fontWeight: 700, color: "primary.main", mb: 0.25 }}>{t("simple.best")}</Typography>
                    )}
                    <Typography sx={{ fontSize: 15 }}>
                      {t("simple.youGive")}: <b style={{ fontFamily: C.mono }}>{fmtBare(youGive)} {symOf(give)}</b>
                    </Typography>
                    <Typography sx={{ fontSize: 15 }}>
                      {t("simple.youGet")}: <b style={{ fontFamily: C.mono }}>{fmtBare(youGet)} {symOf(get)}</b>
                    </Typography>
                    <Typography sx={{ fontSize: 12.5, color: "text.secondary", mt: 0.25 }}>
                      {t("simple.rate", { give: symOf(give), rate: fmtPrice(youGet / youGive), get: symOf(get) })}
                    </Typography>
                  </Box>
                  <Button
                    variant={i === 0 ? "contained" : "outlined"}
                    size="large"
                    disabled={!live(give) || !live(get)}
                    onClick={() => void take(o)}
                    sx={{ minWidth: 140 }}
                  >
                    {t("simple.take")}
                  </Button>
                </CardContent>
              </Card>
            );
          })}
          <Button variant="text" startIcon={<AddIcon />} onClick={() => navigate("post-offer")} sx={{ alignSelf: "flex-start" }}>
            {t("simple.postOwnAlt")}
          </Button>
        </Box>
      )}

      {mine.length > 0 && (
        <Box sx={{ display: "flex", flexDirection: "column", gap: 1, mt: 1 }}>
          <Typography sx={{ fontWeight: 600 }}>{t("simple.mineTitle")}</Typography>
          {mine.map((o) => (
            <Card key={o.swap_id} variant="outlined" sx={{ borderRadius: 3 }}>
              <CardContent sx={{ display: "flex", alignItems: "center", gap: 2, flexWrap: "wrap", py: "12px !important" }}>
                <Typography sx={{ flex: 1, fontSize: 14 }}>
                  {t("simple.mineLine", {
                    give: `${fmtBare(o.body.give_amount)} ${symOf(o.body.give_asset)}`,
                    get: `${fmtBare(o.body.get_amount)} ${symOf(o.body.get_asset)}`,
                  })}
                </Typography>
                <Button color="inherit" variant="outlined" onClick={() => void withdraw(o)}>
                  {t("simple.withdraw")}
                </Button>
              </CardContent>
            </Card>
          ))}
        </Box>
      )}
    </Box>
  );
}
