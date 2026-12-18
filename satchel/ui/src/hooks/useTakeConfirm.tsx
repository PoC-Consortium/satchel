// The single take-confirmation flow, shared by the Corkboard "Take" button and
// the "Paste a slip" entry (PRIVATE_OFFERS.md §6) so both show the IDENTICAL
// summary: who you'd trade with, the amounts you give and
// receive, the safety-timelock timing, the maker-funds-first note, and the
// network-cost breakdown (moved here from the offer rows so the board stays
// scannable — fees belong on the decision screen). The only difference is which
// RPC actually takes the offer (boardtake vs takeoffer).

import { useCallback, useState, type ReactNode } from "react";
import { Box, Button, Typography } from "@mui/material";
import WarningAmberOutlinedIcon from "@mui/icons-material/WarningAmberOutlined";
import { useConfirm } from "../ui/ConfirmProvider";
import { useApp } from "../AppContext";
import { useContacts } from "../contacts";
import { useT } from "../i18n";
import { useDenom } from "../denom";
import { useFx } from "../fx";
import CounterpartyTag from "../components/CounterpartyTag";
import FeePreview from "../components/FeePreview";
import InsufficientFunds from "../components/InsufficientFunds";
import { assessLockFunds } from "../api/tauri";
import { ago, baseQuote, denomLabel, fmtBare, fmtCash, fmtDenom, hours, offerCash } from "../format";
import { C } from "../theme";
import type { OfferBody } from "../api/types";

/** Optional counterparty context so the summary can name who you'd trade with
 *  (the maker id, from the offer or slip). */
export interface TakeCtx {
  from?: string | null;
}

export type ConfirmTake = (b: OfferBody, ctx?: TakeCtx) => Promise<boolean>;

/** Returns `confirmTake(body, ctx?)`: opens the shared summary dialog and
 *  resolves to the user's decision. Callers do the actual RPC. */
export function useTakeConfirm(): ConfirmTake {
  const { symOf } = useApp();
  const { get } = useContacts();
  const { denom } = useDenom();
  const { enabled: fxOn, rateOf } = useFx();
  const confirm = useConfirm();
  const t = useT();

  return useCallback<ConfirmTake>(
    async (b, ctx) => {
      // Denominate the quote coin (BTC-side) to match the board's unit toggle;
      // the base coin stays in whole units.
      const { quote } = baseQuote(b.give_asset, b.get_asset);
      const leg = (sats: number, coin: string) =>
        coin === quote
          ? `${fmtDenom(sats, denom)} ${denomLabel(coin, symOf(coin), denom)}`
          : `${fmtBare(sats)} ${symOf(coin)}`;

      // From the taker's perspective: you give what the maker WANTS (get_*),
      // and you receive what the maker OFFERS (give_*).
      const youGive = leg(b.get_amount, b.get_asset);
      const youGet = leg(b.give_amount, b.give_asset);
      // Muted cash-equivalent on both legs from the user's own Cashrate (issue
      // #56) — one figure, since the legs are equal at the offer's own price.
      const cash = fxOn ? fmtCash(offerCash(b, rateOf)) : null;
      const withCash = (v: string) =>
        cash != null ? (
          <>
            {v}
            <Box component="span" sx={{ color: "text.secondary" }}> · {cash}</Box>
          </>
        ) : (
          v
        );
      const posted = b.created ? t("format.posted", { age: ago(b.created) }) : null;

      // The taker locks the coin they GIVE (the maker's get leg). Pre-flight the
      // funds so the summary warns + disables before the boardtake RPC does.
      const funds = await assessLockFunds(b.get_asset, b.give_asset, b.get_amount);

      // Local "blocked" standing is a personal reminder only — it never stops the
      // trade (atomicity is what protects you), so we warn, not gate.
      const blocked = ctx?.from ? get(ctx.from)?.status === "blocked" : false;

      const row = (label: string, value: ReactNode, valueColor = "text.primary") => (
        <>
          <Typography sx={{ fontSize: 12, color: "text.secondary" }}>{label}</Typography>
          <Box sx={{ textAlign: "right", color: valueColor, fontFamily: C.mono, fontSize: 13.5 }}>{value}</Box>
        </>
      );

      return confirm({
        title: t("takeConfirm.title"),
        wide: true,
        confirmLabel: t("takeConfirm.confirm"),
        confirmDisabled: funds ? !funds.ok : false,
        body: (
          <Box sx={{ display: "flex", flexDirection: "column", gap: 1.5 }}>
            {/* You blocked this counterparty — a personal reminder, not a gate. */}
            {blocked && (
              <Box
                sx={{
                  display: "flex",
                  gap: 1,
                  p: 1.25,
                  borderRadius: 1.5,
                  border: `1px solid ${C.bad}`,
                  bgcolor: "color-mix(in srgb, var(--mui-palette-error-main) 8%, transparent)",
                }}
              >
                <WarningAmberOutlinedIcon sx={{ color: C.bad, fontSize: 20, flex: "none", mt: 0.1 }} />
                <Box>
                  <Typography sx={{ fontSize: 13, fontWeight: 600, color: C.bad }}>
                    {t("contacts.blockedWarning")}
                  </Typography>
                  <Typography sx={{ fontSize: 12.5, color: "text.secondary" }}>
                    {t("contacts.blockedWarningBody")}
                  </Typography>
                </Box>
              </Box>
            )}

            {/* pep-dex: the decision in plain words — what you give, what you
                get, how long it takes and what happens if it fails. */}
            <Box
              sx={{
                display: "grid",
                gridTemplateColumns: "auto 1fr",
                rowGap: 0.75,
                columnGap: 1.5,
                border: `1px solid ${C.line}`,
                borderRadius: 1.5,
                p: 1.5,
                alignItems: "center",
              }}
            >
              {row(t("takeConfirm.youGive"), withCash(youGive))}
              {row(t("takeConfirm.youReceive"), withCash(youGet), "primary.main")}
            </Box>
            <Typography sx={{ fontSize: 13.5 }}>{t("simple.duration")}</Typography>
            <Typography sx={{ fontSize: 13.5 }}>
              {t("simple.safety", { sym: symOf(b.get_asset), h: hours(b.t2_secs) })}
            </Typography>

            <TakeDetails>
              {ctx?.from && (
                <Box sx={{ display: "flex", alignItems: "center", gap: 1, flexWrap: "wrap" }}>
                  <Typography sx={{ fontSize: 12, color: "text.secondary", mr: 0.5 }}>
                    {t("takeConfirm.counterparty")}
                  </Typography>
                  <CounterpartyTag id={ctx.from} interactive={false} />
                </Box>
              )}
              <Box sx={{ display: "grid", gridTemplateColumns: "auto 1fr", rowGap: 0.6, columnGap: 1.5, alignItems: "center" }}>
                {row(
                  t("takeConfirm.safetyRefund"),
                  <>
                    {hours(b.t2_secs)}h / {hours(b.t1_secs)}h
                  </>,
                )}
                {posted && row(t("takeConfirm.offerAge"), <span style={{ color: C.dim }}>{posted}</span>)}
              </Box>
              <Typography sx={{ fontSize: 12.5, color: "text.secondary" }}>
                {t("takeConfirm.makerFundsFirst", { sym: symOf(b.give_asset) })}
              </Typography>
            </TakeDetails>

            {/* Network-cost summary — taker-perspective legs (you fund the coin
                you give, redeem the coin you get). Corkboard charges nothing. */}
            <FeePreview giveCoin={b.get_asset} getCoin={b.give_asset} />
            <InsufficientFunds check={funds} />
          </Box>
        ),
      });
    },
    [confirm, symOf, denom, fxOn, rateOf, t, get],
  );
}

/** pep-dex: the technical part of the take summary, folded by default. */
function TakeDetails({ children }: { children: ReactNode }) {
  const t = useT();
  const [open, setOpen] = useState(false);
  return (
    <Box>
      <Button size="small" variant="text" color="inherit" onClick={() => setOpen((v) => !v)} sx={{ px: 0, color: "text.secondary" }}>
        {open ? t("fees.hideDetails") : t("simple.aboutOffer")}
      </Button>
      {open && <Box sx={{ display: "flex", flexDirection: "column", gap: 1, mt: 0.5 }}>{children}</Box>}
    </Box>
  );
}
