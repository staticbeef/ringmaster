"""Make our own CA and a certificate for the hosts the client looks up by name (normal TLS checks).

    python -I tools/make_ca.py <out_dir> [--reissue]

Writes into out_dir:
  ca.key, ca.crt     our CA (10 years), made once. ca.key is secret: never print, copy or commit it.
  <hash>.0           ca.crt under the file name Android's CA store expects (subject_hash_old).
  hosts.key, hosts.crt
                     a certificate signed by our CA for every name in tools/device/hosts.txt, plus
                     localhost and 127.0.0.1. hosts.key is secret.

If the CA exists it is reused (the device keeps trusting it). An existing hosts certificate is only
replaced with --reissue, e.g. after adding names to hosts.txt.

This is not the pinned key for the game and login servers (that is tools/make_server_key.py).
"""
import datetime
import hashlib
import ipaddress
import os
import subprocess
import sys

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def host_names():
    with open(os.path.join(ROOT, "tools", "device", "hosts.txt"), encoding="utf-8") as f:
        return [l.strip() for l in f if l.strip() and not l.startswith("#")] + ["localhost"]


def write_key(path, key, replace=False):
    flags = os.O_WRONLY | os.O_CREAT | (os.O_TRUNC if replace else os.O_EXCL)
    fd = os.open(path, flags, 0o600)
    with os.fdopen(fd, "wb") as f:
        f.write(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                  serialization.NoEncryption()))


def make_ca(out, now):
    ca_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    ca_name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "NUC Local CA")])
    ca = (x509.CertificateBuilder()
          .subject_name(ca_name).issuer_name(ca_name).public_key(ca_key.public_key())
          .serial_number(x509.random_serial_number())
          .not_valid_before(now - datetime.timedelta(days=1))
          .not_valid_after(now + datetime.timedelta(days=3650))
          .add_extension(x509.BasicConstraints(ca=True, path_length=0), critical=True)
          .add_extension(x509.KeyUsage(digital_signature=False, content_commitment=False,
                                       key_encipherment=False, data_encipherment=False,
                                       key_agreement=False, key_cert_sign=True, crl_sign=True,
                                       encipher_only=False, decipher_only=False), critical=True)
          .add_extension(x509.SubjectKeyIdentifier.from_public_key(ca_key.public_key()), critical=False)
          .sign(ca_key, hashes.SHA256()))
    write_key(os.path.join(out, "ca.key"), ca_key)
    with open(os.path.join(out, "ca.crt"), "wb") as f:
        f.write(ca.public_bytes(serialization.Encoding.PEM))
    # Android's CA file name (openssl "subject_hash_old"): the first four bytes of the MD5 of the
    # DER subject name, read little-endian.
    digest = hashlib.md5(ca.subject.public_bytes()).digest()
    store_name = f"{int.from_bytes(digest[:4], 'little'):08x}.0"
    with open(os.path.join(out, store_name), "wb") as f:
        f.write(ca.public_bytes(serialization.Encoding.PEM))
    print(f"new CA: ca.key (secret), ca.crt, {store_name}")


def main():
    out = sys.argv[1]
    reissue = "--reissue" in sys.argv
    hosts = host_names()
    os.makedirs(out, exist_ok=True)
    now = datetime.datetime.now(datetime.timezone.utc)
    if not os.path.exists(os.path.join(out, "ca.key")):
        make_ca(out, now)
    if os.path.exists(os.path.join(out, "hosts.crt")) and not reissue:
        sys.exit("hosts.crt exists; pass --reissue to replace it")

    with open(os.path.join(out, "ca.key"), "rb") as f:
        ca_key = serialization.load_pem_private_key(f.read(), password=None)
    with open(os.path.join(out, "ca.crt"), "rb") as f:
        ca_pem = f.read()
    ca = x509.load_pem_x509_certificate(ca_pem)

    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    sans = [x509.DNSName(h) for h in hosts] + [x509.IPAddress(ipaddress.ip_address("127.0.0.1"))]
    leaf = (x509.CertificateBuilder()
            .subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, hosts[0])]))
            .issuer_name(ca.subject).public_key(key.public_key())
            .serial_number(x509.random_serial_number())
            .not_valid_before(now - datetime.timedelta(days=1))
            .not_valid_after(now + datetime.timedelta(days=396))  # whole validity 397 days: Chrome-based WebViews refuse more than 398 (net error -213)
            .add_extension(x509.SubjectAlternativeName(sans), critical=False)
            .add_extension(x509.BasicConstraints(ca=False, path_length=None), critical=True)
            .add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]), critical=False)
            .add_extension(x509.AuthorityKeyIdentifier.from_issuer_public_key(ca_key.public_key()),
                           critical=False)
            .sign(ca_key, hashes.SHA256()))
    write_key(os.path.join(out, "hosts.key"), key, replace=reissue)
    with open(os.path.join(out, "hosts.crt"), "wb") as f:
        f.write(leaf.public_bytes(serialization.Encoding.PEM) + ca_pem)  # leaf + chain
    print(f"wrote hosts.key (secret), hosts.crt for: {', '.join(hosts)}")


if __name__ == "__main__":
    main()
