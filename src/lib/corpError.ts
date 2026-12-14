// Why a corporate tunnel is down, in words for the user where it is a known
// case: the engine reports its own (engine/ovpn.go, engine/pki.go) and the
// servers' reasons, in English.

/** An i18n key under `corp` with its parameters, or null to show the reason as it is. */
export interface CorpErrorText {
  key: string;
  params?: Record<string, string | number>;
}

export function corpErrorText(error: string): CorpErrorText | null {
  const wrongPin = /hardware key: wrong PIN(?: \((\d+) attempts? left\))?/.exec(error);
  if (wrongPin) return wrongPin[1] !== undefined ? { key: "pinWrongLeft", params: { left: Number(wrongPin[1]) } } : { key: "pinWrong" };
  if (/hardware key: the PIN is blocked/.test(error)) return { key: "pinBlocked" };
  if (/hardware key: no PIN/.test(error)) return { key: "pinMissing" };
  if (/hardware key: another program holds the key/.test(error)) return { key: "keyBusy" };
  if (/hardware key: another certificate than before/.test(error)) return { key: "keySwapped" };
  if (/may want a client certificate/.test(error)) return { key: "certWanted" };
  if (/hardware key: (not found|no certificate with a key|no smart card certificate|no PIV certificate)/.test(error)) return { key: "keyMissing" };
  if (/hardware key: cannot reach pcscd|cannot reach pcscd/.test(error)) return { key: "pcscdMissing" };
  if (/no touch in time/.test(error)) return { key: "touchTimeout" };
  if (/hardware key: not supported/.test(error)) return { key: "keyUnsupported" };
  if (error.includes("AUTH_FAILED")) return { key: "authFailed" };
  if (/mac verify failure|PKCS12/i.test(error)) return { key: "certPasswordWrong" };
  return null;
}
