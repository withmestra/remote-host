# /// script
# dependencies = ["cryptography"]
# ///
import base64,json
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
sk=Ed25519PrivateKey.from_private_bytes(bytes([7]*32))
def mk(perms,flags,nb,exp,nonce):
    p=bytes([2])+bytes([0x11]*16)+bytes([0x22]*16)+bytes([0x33]*16)+bytes([perms])+nb.to_bytes(8,'big')+exp.to_bytes(8,'big')+bytes([nonce]*16)+bytes([flags])
    assert len(p)==83
    s=sk.sign(b"mestra-remote-ticket-v2\x00"+p)
    return p.hex(), base64.urlsafe_b64encode(p+s).decode().rstrip('=')
out={}
for name,(perms,flags) in {"view_notice":(1,4),"control_clipboard_file":(3,3),"control_all":(3,7)}.items():
    ph,w=mk(perms,flags,1800000000,1800000300,0xa0+perms+flags)
    out[name]={"payload_hex":ph,"ticket":w,"chars":len(w)}
from cryptography.hazmat.primitives import serialization
out["public_key_hex"]=sk.public_key().public_bytes(serialization.Encoding.Raw,serialization.PublicFormat.Raw).hex()
print(json.dumps(out,indent=1))
