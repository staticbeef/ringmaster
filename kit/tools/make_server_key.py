"""Make the local server's TLS key and certificate, and the pin string the client compares against.

    python -I tools/make_server_key.py <out_dir>

Writes into out_dir (refuses to overwrite):
  server.key   private key, PEM. Secret: never print, copy or commit it.
  server.crt   self-signed certificate for that key (the client checks only the public key,
               not the CA or the host name, so self-signed is fine).
  pin_hex.txt  upper-case hex of the RSA public key (PKCS#1 DER). This is what the client compares
               with, and what tools/swap_pin.py writes into the running game.

The client's built-in keys are RSA-2048 with exponent 65537, 540 hex characters. Ours must have the same
length so it can replace one in place.
"""
import datetime
import ipaddress
import os
import sys

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.x509.oid import NameOID

PIN_LEN = 540


def main():
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    paths = {n: os.path.join(out, n) for n in ("server.key", "server.crt", "pin_hex.txt")}
    for p in paths.values():
        if os.path.exists(p):
            sys.exit(f"{p} exists; not overwriting")

    while True:
        key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        pin = key.public_key().public_bytes(
            serialization.Encoding.DER, serialization.PublicFormat.PKCS1).hex().upper()
        if len(pin) == PIN_LEN:
            break

    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "nuc-local")])
    now = datetime.datetime.now(datetime.timezone.utc)
    cert = (x509.CertificateBuilder()
            .subject_name(name).issuer_name(name)
            .public_key(key.public_key())
            .serial_number(x509.random_serial_number())
            .not_valid_before(now - datetime.timedelta(days=1))
            .not_valid_after(now + datetime.timedelta(days=3650))
            .add_extension(x509.SubjectAlternativeName([
                x509.DNSName("localhost"), x509.IPAddress(ipaddress.ip_address("127.0.0.1"))]),
                critical=False)
            .sign(key, hashes.SHA256()))

    fd = os.open(paths["server.key"], os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "wb") as f:
        f.write(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                  serialization.NoEncryption()))
    with open(paths["server.crt"], "wb") as f:
        f.write(cert.public_bytes(serialization.Encoding.PEM))
    with open(paths["pin_hex.txt"], "w") as f:
        f.write(pin + "\n")
    print(f"wrote {out}: server.key (secret), server.crt, pin_hex.txt ({len(pin)} chars)")


if __name__ == "__main__":
    main()
