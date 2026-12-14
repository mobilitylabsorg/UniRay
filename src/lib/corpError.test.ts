import { describe, expect, it } from "vitest";

import { corpErrorText } from "./corpError";

describe("a corporate tunnel's error in words", () => {
  it("tells a wrong PIN with the attempts left", () => {
    expect(corpErrorText("hardware key: wrong PIN (2 attempts left)")).toEqual({ key: "pinWrongLeft", params: { left: 2 } });
    expect(corpErrorText("hardware key: wrong PIN (1 attempt left)")).toEqual({ key: "pinWrongLeft", params: { left: 1 } });
    expect(corpErrorText("hardware key: wrong PIN")).toEqual({ key: "pinWrong" });
    expect(corpErrorText("hardware key: the PIN is blocked; unblock it with the PUK")).toEqual({ key: "pinBlocked" });
  });

  it("tells a missing key, pcscd and a touch that did not come", () => {
    expect(corpErrorText("hardware key: not found; plug it in (pcscd sees no card)")?.key).toBe("keyMissing");
    expect(corpErrorText("hardware key: no certificate with a key on it; is the key plugged in?")?.key).toBe("keyMissing");
    expect(corpErrorText("cannot reach pcscd (/run/pcscd/pcscd.comm): dial unix: no such file; is the pcscd service running?")?.key).toBe(
      "pcscdMissing",
    );
    expect(corpErrorText("hardware key: no touch in time")?.key).toBe("touchTimeout");
    expect(corpErrorText("hardware key: no PIN: connect again and enter it")?.key).toBe("pinMissing");
    expect(corpErrorText("hardware key: another program holds the key (GnuPG's scdaemon? gpgconf --kill scdaemon)")?.key).toBe("keyBusy");
    expect(corpErrorText("hardware key: another certificate than before (another key?): connect again and enter its PIN")?.key).toBe("keySwapped");
  });

  it("tells a server that wants a client certificate the login does not give", () => {
    expect(
      corpErrorText(
        'the server went silent after its certificate: it may want a client certificate, which this profile does not have (on a hardware key? turn on "Certificate on a hardware key")',
      )?.key,
    ).toBe("certWanted");
  });

  it("keeps the known server reasons and leaves the rest as they are", () => {
    expect(corpErrorText("AUTH_FAILED")?.key).toBe("authFailed");
    expect(corpErrorText("mac verify failure")?.key).toBe("certPasswordWrong");
    expect(corpErrorText("TLS handshake failed")).toBeNull();
  });
});
