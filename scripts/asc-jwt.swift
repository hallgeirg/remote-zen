import Foundation
import CryptoKit
let keyPath = CommandLine.arguments[1], kid = CommandLine.arguments[2], iss = CommandLine.arguments[3]
let pem = try! String(contentsOfFile: keyPath, encoding: .utf8)
let key = try! P256.Signing.PrivateKey(pemRepresentation: pem)
func b64(_ d: Data) -> String { d.base64EncodedString().replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "") }
let now = Int(Date().timeIntervalSince1970)
let header = try! JSONSerialization.data(withJSONObject: ["alg": "ES256", "kid": kid, "typ": "JWT"])
let payload = try! JSONSerialization.data(withJSONObject: ["iss": iss, "iat": now, "exp": now + 1100, "aud": "appstoreconnect-v1"])
let input = b64(header) + "." + b64(payload)
let sig = try! key.signature(for: Data(input.utf8))
print(input + "." + b64(sig.rawRepresentation))
