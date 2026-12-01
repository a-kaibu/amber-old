// Use an independently implemented TLS peer. The noncritical extension makes Certificate
// span TLS records, without changing the fixture's RSA public key or its pin.
const crypto = require("node:crypto");
const tls = require("node:tls");
const {privateKey, publicKey} = crypto.generateKeyPairSync("rsa", {modulusLength: 2048});
function tlv(tag, value) {
    const width = value.length;
    const length = width < 128 ? [width] : width < 256 ? [129, width] : [130, width >> 8, width & 255];
    return Buffer.concat([Buffer.from([tag, ...length]), value]);
}
const seq = (...values) => tlv(48, Buffer.concat(values));
const asn = value => Buffer.from(value, "hex");
const algorithm = asn("300d06092a864886f70d01010b0500");
const version = asn("a003020102");
const name = seq(tlv(49, seq(asn("0603550403"), tlv(12, Buffer.from("example.test")))));
const validity = seq(tlv(23, Buffer.from("250101000000Z")), tlv(23, Buffer.from("450101000000Z")));
const extension = seq(asn("06032a0304"), tlv(4, tlv(4, Buffer.alloc(16500, 65))));
const tbs = seq(version, asn("020101"), algorithm, name, validity, name,
    publicKey.export({type: "spki", format: "der"}), tlv(163, seq(extension)));
const signature = crypto.sign("sha256", tbs, privateKey);
const der = seq(tbs, algorithm, tlv(3, Buffer.concat([Buffer.from([0]), signature])));
const cert = "-----BEGIN CERTIFICATE-----\n" + der.toString("base64").match(/.{1,64}/g).join("\n") +
    "\n-----END CERTIFICATE-----\n";
const server = tls.createServer({
    key: privateKey.export({type: "pkcs8", format: "pem"}), cert, sigalgs: "rsa_pss_rsae_sha256",
    minVersion: "TLSv1.3", maxVersion: "TLSv1.3", ecdhCurve: "X25519", ciphers: "TLS_CHACHA20_POLY1305_SHA256",
}, socket => {
    let total = 0;
    socket.on("data", data => {
        total += data.length;
        socket.write(data);
        if (total >= 20) socket.end();
    });
    socket.on("error", () => {});
});
server.on("tlsClientError", () => {});
server.listen(0, "127.0.0.1", () => console.log(JSON.stringify({
    port: server.address().port,
    pin: crypto.createHash("sha256").update(der).digest("hex"),
})));
process.stdin.on("end", () => { server.close(); process.exit(0); });
process.stdin.resume();
