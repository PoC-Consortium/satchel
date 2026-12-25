import { useCallback, useEffect, useState } from "react";
import {
  Alert,
  Button,
  Dialog,
  DialogActions,
  DialogContent,
  DialogTitle,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableRow,
  Tooltip,
  Typography,
} from "@mui/material";
import { errMsg, rpc } from "../api/tauri";
import { useApp } from "../AppContext";
import { useT } from "../i18n";
import { fmtBare, fmtNativeBare } from "../format";
import { C } from "../theme";
import type { AccountTx, CoinInfo } from "../api/types";

// What the wallet account of a token on a contract chain (USDT on TRON) has
// done: the token and the fee coin in and out, the steps of each swap, and
// what each cost in the fee coin. Read from a network address that keeps a
// history of accounts; a plain node keeps none, and the dialog then says so.

const WHAT: Record<AccountTx["what"], string> = {
  received: "wallets.activityReceived",
  sent: "wallets.activitySent",
  swap_lock: "wallets.activitySwapLock",
  swap_claim: "wallets.activitySwapClaim",
  swap_refund: "wallets.activitySwapRefund",
  swap_in: "wallets.activitySwapIn",
  approve: "wallets.activityApprove",
  call: "wallets.activityCall",
};

const short = (s: string) => (s.length > 14 ? `${s.slice(0, 6)}…${s.slice(-6)}` : s);

export function AccountActivityDialog({ coin, onClose }: { coin: CoinInfo; onClose: () => void }) {
  const t = useT();
  const { showToast } = useApp();
  const [txs, setTxs] = useState<AccountTx[] | null>(null);
  const [available, setAvailable] = useState(true);
  const [err, setErr] = useState("");
  const gasSym = coin.gas_symbol ?? "";
  const gasDecimals = coin.gas_decimals ?? 6;

  const load = useCallback(async () => {
    try {
      const r = await rpc<{ available: boolean; transactions: AccountTx[] }>("listtransactions", [
        coin.id,
      ]);
      setTxs(r.transactions);
      setAvailable(r.available);
      setErr("");
    } catch (e) {
      setErr(errMsg(e));
    }
  }, [coin.id]);

  useEffect(() => {
    void load();
  }, [load]);

  const copy = (text: string) => {
    void navigator.clipboard.writeText(text);
    showToast(t("wallets.copied"));
  };
  const amount = (tx: AccountTx) => {
    const n = Number(tx.amount);
    if (!n) return "—";
    const text = tx.native ? fmtNativeBare(n, gasDecimals) : fmtBare(n, coin.id);
    return `${tx.incoming ? "+" : "−"}${text} ${tx.native ? gasSym : coin.symbol}`;
  };

  return (
    <Dialog open onClose={onClose} maxWidth="md" fullWidth>
      <DialogTitle>{t("wallets.activityTitle", { sym: coin.symbol })}</DialogTitle>
      <DialogContent>
        {err && (
          <Alert icon={false} variant="outlined" severity="error" sx={{ mb: 1.5 }}>
            {err}
          </Alert>
        )}
        {!available ? (
          <Typography sx={{ color: "text.secondary", fontSize: 14, py: 2 }}>
            {t("wallets.activityNoIndex", { sym: coin.symbol })}
          </Typography>
        ) : txs && txs.length === 0 ? (
          <Typography sx={{ color: "text.secondary", fontSize: 14, py: 2 }}>
            {t("wallets.activityEmpty")}
          </Typography>
        ) : (
          <>
            <Table size="small">
              <TableHead>
                <TableRow>
                  <TableCell>{t("wallets.activityWhen")}</TableCell>
                  <TableCell>{t("wallets.activityWhat")}</TableCell>
                  <TableCell align="right">{t("wallets.activityAmountPlain")}</TableCell>
                  <TableCell align="right">{t("wallets.activityFeeIn", { gas: gasSym })}</TableCell>
                  <TableCell>{t("wallets.activityWith")}</TableCell>
                  <TableCell>{t("wallets.activityTxid")}</TableCell>
                </TableRow>
              </TableHead>
              <TableBody>
                {(txs ?? []).map((tx, i) => (
                  <TableRow key={`${tx.txid}:${i}`}>
                    <TableCell sx={{ whiteSpace: "nowrap" }}>
                      {new Date(tx.timestamp * 1000).toLocaleString()}
                    </TableCell>
                    <TableCell>
                      {t(WHAT[tx.what] ?? "wallets.activityCall")}
                      {tx.failed ? (
                        <Typography component="span" sx={{ color: "error.main", fontSize: 12, ml: 0.75 }}>
                          {t("wallets.activityFailed")}
                        </Typography>
                      ) : (
                        !tx.confirmed && (
                          <Typography component="span" sx={{ color: "warning.main", fontSize: 12, ml: 0.75 }}>
                            {t("wallets.activityPending")}
                          </Typography>
                        )
                      )}
                    </TableCell>
                    <TableCell
                      align="right"
                      sx={{
                        fontFamily: C.mono,
                        whiteSpace: "nowrap",
                        color: !Number(tx.amount)
                          ? "text.secondary"
                          : tx.incoming
                            ? "success.main"
                            : "warning.main",
                      }}
                    >
                      {amount(tx)}
                    </TableCell>
                    <TableCell align="right" sx={{ fontFamily: C.mono, color: "text.secondary" }}>
                      {tx.fee_native != null ? fmtNativeBare(tx.fee_native, gasDecimals) : "—"}
                    </TableCell>
                    <TableCell sx={{ fontFamily: C.mono, fontSize: 11.5, whiteSpace: "nowrap" }}>
                      {tx.counterparty ? (
                        <Tooltip title={tx.counterparty}>
                          <span>
                            {tx.counterparty === coin.htlc_contract
                              ? t("swaps.audit.contract")
                              : short(tx.counterparty)}
                          </span>
                        </Tooltip>
                      ) : (
                        "—"
                      )}
                    </TableCell>
                    <TableCell sx={{ fontFamily: C.mono, fontSize: 11.5, whiteSpace: "nowrap" }}>
                      <Tooltip title={t("swaps.audit.copy")}>
                        <Button
                          size="small"
                          color="inherit"
                          onClick={() => copy(tx.txid)}
                          sx={{ fontFamily: C.mono, fontSize: 11.5, minWidth: 0, p: 0.25 }}
                        >
                          {short(tx.txid)}
                        </Button>
                      </Tooltip>
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
            <Typography sx={{ color: "text.secondary", fontSize: 12, mt: 1.5 }}>
              {t("wallets.activitySource")}
            </Typography>
          </>
        )}
      </DialogContent>
      <DialogActions sx={{ px: 3, pb: 2 }}>
        <Button color="inherit" onClick={() => void load()} sx={{ mr: "auto" }}>
          {t("wallets.refresh")}
        </Button>
        <Button variant="contained" onClick={onClose}>
          {t("wallets.close")}
        </Button>
      </DialogActions>
    </Dialog>
  );
}
