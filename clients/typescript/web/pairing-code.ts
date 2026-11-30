import qrcode from "qrcode-generator";

export function pairingCode(invitation: string): Blob {
  const symbol = qrcode(0, "M");
  symbol.addData(invitation);
  symbol.make();
  const uri = symbol.createDataURL(4);
  const encoded = uri.slice(uri.indexOf(",") + 1);
  const bytes = Uint8Array.from(atob(encoded), byte => byte.charCodeAt(0));
  return new Blob([bytes], { type: "image/gif" });
}
