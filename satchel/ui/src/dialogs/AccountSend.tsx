import { useEffect, useState } from "react";
import {
  Alert,
  Button,
  Dialog,
  DialogActions,
  DialogContent,
  DialogContentText,
  DialogTitle,
  InputAdornment,
  TextField,
  Typography,
} from "@mui/material";
import { errMsg, rpc } from "../api/tauri";
import { useApp } from "../AppContext";
import { useT } from "../i18n";
import {
  canonicalAmount,
  decimalsOf,
  fmtBare,
  fmtNative,
  fmtNativeBare,
  fractionDigits,
  parseAmount,
  sanitizeAmountInput,
} from "../format";
import { C } from "../theme";
import type { CoinInfo, SendFeeEstimates } from "../api/types";
import { ConfirmRow } from "./WalletActions";

// Send out of the wallet account of a token on a contract chain (USDT on
// TRON). The account holds two things: the token, and the chain's own coin
// that pays every fee (TRX). Both leave by this dialog — `asset` says which.
// There is no fee to choose: the chain meters it, and it is always paid in
// the chain's own coin, so a token send needs some of that in the account.

export function AccountSendDialog({
  coin,
  asset,
  balance,
  onClose,
  onSent,
}: {
  coin: CoinInfo;
  /** "token" = the coin itself (USDT); "gas" = the chain's fee coin (TRX). */
  asset: "token" | "gas";
  /** Token balance in its smallest units (the fee coin's comes from `coin`). */
  balance: number | undefined;
  onClose: () => void;
  onSent: () => void | Promise<void>;
}) {
  const { log } = useApp();
  const t = useT();
  const gas = asset === "gas";
  const gasSym = coin.gas_symbol ?? "";
  const gasDecimals = coin.gas_decimals ?? 6;
  const sym = gas ? gasSym : coin.symbol;
  const decimals = gas ? gasDecimals : decimalsOf(coin.id);
  const have = gas ? (coin.gas_balance ?? undefined) : balance;
  const fmtHave = (n: number) => (gas ? fmtNativeBare(n, gasDecimals) : fmtBare(n, coin.id));

  const [address, setAddress] = useState("");
  const [amount, setAmount] = useState("");
  const [sendAll, setSendAll] = useState(false);
  const [err, setErr] = useState("");
  const [busy, setBusy] = useState(false);
  const [confirming, setConfirming] = useState(false);
  // The fee, in the chain's own coin: a preview at the network's current
  // energy price — the chain charges what the transaction really uses.
  const [feeNative, setFeeNative] = useState<number | null>(null);

  useEffect(() => {
    let alive = true;
    rpc<SendFeeEstimates>("estimatesendfee", [coin.id])
      .then((f) => {
        if (alive) setFeeNative((gas ? f.native_fee_native : f.token_fee_native) ?? null);
      })
      .catch(() => alive && setFeeNative(null));
    return () => {
      alive = false;
    };
  }, [coin.id, gas]);

  const typed = parseAmount(amount);
  const units = sendAll ? (have ?? 0) : Math.round(typed * 10 ** decimals);
  const tooFine = !sendAll && fractionDigits(amount) > decimals;
  // The fee coin pays its own fee; a token send pays it from the fee coin.
  const overspend = !sendAll && have != null && units + (gas ? (feeNative ?? 0) : 0) > have;
  const noGasForFee =
    !gas && feeNative != null && coin.gas_balance != null && coin.gas_balance < feeNative;

  function review() {
    if (!address.trim()) return setErr(t("wallets.sendNeedAddress"));
    if (!(units > 0)) return setErr(t("wallets.sendNeedAmount"));
    setErr("");
    setConfirming(true);
  }

  async function send() {
    setErr("");
    setBusy(true);
    try {
      const amt = sendAll ? "all" : canonicalAmount(amount);
      const r = await rpc<{ txid: string }>(gas ? "sendgas" : "sendtoaddress", [
        coin.id,
        address.trim(),
        amt,
      ]);
      log(t("wallets.sendBroadcast", { txid: r.txid.slice(0, 16), sym }));
      onClose();
      await onSent();
    } catch (e) {
      setErr(errMsg(e));
      setBusy(false);
    }
  }

  const feeText =
    feeNative != null ? t("wallets.accountFee", { fee: fmtNative(feeNative, gasDecimals), gas: gasSym }) : " ";

  return (
    <Dialog open onClose={busy ? undefined : onClose} maxWidth="sm" fullWidth>
      <DialogTitle>
        {confirming ? t("wallets.sendConfirmTitle", { sym }) : t("wallets.sendTitle", { sym })}
      </DialogTitle>
      {confirming ? (
        <DialogContent>
          <ConfirmRow label={t("wallets.sendConfirmRecipient")} value={address.trim()} mono />
          <ConfirmRow label={t("wallets.sendConfirmAmount")} value={`${fmtHave(units)} ${sym}`} mono />
          {feeNative != null && (
            <ConfirmRow
              label={t("wallets.sendConfirmFee")}
              value={`~${fmtNative(feeNative, gasDecimals)} ${gasSym}`}
              mono
            />
          )}
          <Alert icon={false} variant="outlined" severity="warning" sx={{ mt: 2 }}>
            {t("wallets.sendIrreversible")}
          </Alert>
          {busy && (
            <Typography sx={{ color: "text.secondary", fontSize: 12.5, mt: 1.25 }}>
              {t("wallets.accountSending")}
            </Typography>
          )}
          {err && <Typography sx={{ color: "error.main", fontSize: 13, mt: 1.25 }}>{err}</Typography>}
        </DialogContent>
      ) : (
        <DialogContent>
          <DialogContentText sx={{ mb: 2 }}>
            {t("wallets.sendIntro", { balance: have != null ? fmtHave(have) : "…", sym })}
          </DialogContentText>
          <TextField
            label={t("wallets.sendAddressLabel", { sym })}
            value={address}
            onChange={(e) => setAddress(e.target.value)}
            fullWidth
            slotProps={{ htmlInput: { style: { fontFamily: C.mono } } }}
          />
          <TextField
            label={t("wallets.sendAmountLabel")}
            value={sendAll && have != null ? fmtHave(have) : amount}
            onChange={(e) => {
              setSendAll(false);
              setAmount(sanitizeAmountInput(e.target.value));
            }}
            error={overspend || tooFine}
            helperText={
              tooFine
                ? t("makeOffer.tooManyDecimals", { sym, n: decimals })
                : overspend
                  ? t("wallets.sendOverBalance")
                  : " "
            }
            fullWidth
            sx={{ mt: 2 }}
            slotProps={{
              htmlInput: { inputMode: "decimal", style: { fontFamily: C.mono } },
              input: {
                endAdornment: (
                  <InputAdornment position="end">
                    {/* The fee coin pays its own fee, so "everything" is not a
                        round number there: only the token offers it. */}
                    {!gas && (
                      <Button
                        size="small"
                        color={sendAll ? "primary" : "inherit"}
                        disabled={busy || !have}
                        onClick={() => setSendAll(true)}
                        sx={{ minWidth: 0, mr: 0.5 }}
                      >
                        {t("wallets.sendMax")}
                      </Button>
                    )}
                    {sym}
                  </InputAdornment>
                ),
              },
            }}
          />
          <Typography sx={{ color: "text.secondary", fontSize: 12, mt: 1 }}>{feeText}</Typography>
          {noGasForFee && (
            <Alert icon={false} variant="outlined" severity="warning" sx={{ mt: 1.5 }}>
              {t("wallets.accountNoGas", { sym: coin.symbol, gas: gasSym })}
            </Alert>
          )}
          {err && <Typography sx={{ color: "error.main", fontSize: 13, mt: 1.25 }}>{err}</Typography>}
        </DialogContent>
      )}
      <DialogActions sx={{ px: 3, pb: 2 }}>
        <Button color="inherit" onClick={onClose} disabled={busy} sx={{ mr: "auto" }}>
          {t("common.cancel")}
        </Button>
        {confirming ? (
          <>
            <Button color="inherit" onClick={() => setConfirming(false)} disabled={busy}>
              {t("wallets.sendBack")}
            </Button>
            <Button variant="contained" onClick={() => void send()} disabled={busy}>
              {t("wallets.sendConfirm")}
            </Button>
          </>
        ) : (
          <Button variant="contained" onClick={review} disabled={busy || overspend || tooFine}>
            {t("wallets.sendReview")}
          </Button>
        )}
      </DialogActions>
    </Dialog>
  );
}
