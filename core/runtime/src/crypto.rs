//! The Armv8.0 cryptographic extension: AES rounds, SHA-1, SHA-256 and the 64-bit polynomial
//! multiply. One of these stands in for dozens of guest instructions of a software cipher or hash,
//! which is why the runtime advertises them in `HWCAP`. All of it is plain integer arithmetic, with
//! lanes and loops written out: iterator and array adapters are not reliably inlined here.

const fn double(a: u8) -> u8 {
    (a << 1) ^ (0x1b & (a >> 7).wrapping_neg())
}
/// The AES S-box and its inverse, from the definition: walk the field with the generator 3 and its
/// inverse together, and apply the affine map to each inverse.
const fn boxes() -> ([u8; 256], [u8; 256]) {
    let (mut forward, mut inverse) = ([0u8; 256], [0u8; 256]);
    let (mut p, mut q) = (1u8, 1u8);
    loop {
        p ^= double(p);
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        q ^= 0x09 & (q >> 7).wrapping_neg();
        let value = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4) ^ 0x63;
        forward[p as usize] = value;
        inverse[value as usize] = p;
        if p == 1 {
            break;
        }
    }
    forward[0] = 0x63;
    inverse[0x63] = 0;
    (forward, inverse)
}
static BOXES: ([u8; 256], [u8; 256]) = boxes();

/// Substitute every byte and shift the rows; `STEP` is 5 for ShiftRows and 13 for its inverse.
#[inline(always)]
fn substitute<const STEP: usize>(state: u128, table: &[u8; 256]) -> u128 {
    let bytes = state.to_le_bytes();
    let mut result = [0; 16];
    let mut i = 0;
    while i < 16 {
        result[i] = table[bytes[i * STEP % 16] as usize];
        i += 1;
    }
    u128::from_le_bytes(result)
}
/// Rotate each column down by `8 * bytes` bits: byte `i` takes the value of byte `i + bytes`.
#[inline(always)]
fn columns(state: u128, bytes: u32) -> u128 {
    const LOW: u128 = 0x0000_0001_0000_0001_0000_0001_0000_0001;
    let bits = bytes * 8;
    let keep = LOW * u128::from(u32::MAX >> bits);
    ((state >> bits) & keep) | ((state << (32 - bits)) & !keep)
}
/// Multiply every byte by two in the AES field.
#[inline(always)]
fn double_all(state: u128) -> u128 {
    const ONES: u128 = 0x0101_0101_0101_0101_0101_0101_0101_0101;
    let carries = (state >> 7) & ONES;
    ((state & !(ONES << 7)) << 1) ^ (carries * 0x1b)
}
#[inline(always)]
fn mix(state: u128) -> u128 {
    let next = columns(state, 1);
    double_all(state ^ next) ^ next ^ columns(state, 2) ^ columns(state, 3)
}
#[inline(always)]
fn unmix(state: u128) -> u128 {
    mix(state ^ double_all(double_all(state ^ columns(state, 2))))
}

#[inline(always)]
pub(crate) fn words(value: u128) -> [u32; 4] {
    [value as u32, (value >> 32) as u32, (value >> 64) as u32, (value >> 96) as u32]
}
#[inline(always)]
pub(crate) fn join([a, b, c, d]: [u32; 4]) -> u128 {
    let (low, high) = (a as u64 | (b as u64) << 32, c as u64 | (d as u64) << 32);
    low as u128 | (high as u128) << 64
}

/// Four SHA-1 rounds on `x` = a, b, c, d and `e`; `f` mixes b, c and d.
#[inline(always)]
fn sha1(x: u128, mut e: u32, w: u128, f: impl Fn(u32, u32, u32) -> u32) -> u128 {
    let [mut a, mut b, mut c, mut d] = words(x);
    let w = words(w);
    let mut i = 0;
    while i < 4 {
        let w = w[i];
        i += 1;
        let next = e.wrapping_add(a.rotate_left(5)).wrapping_add(f(b, c, d)).wrapping_add(w);
        (a, b, c, d, e) = (next, a, b.rotate_left(30), c, d);
    }
    join([a, b, c, d])
}
#[inline(always)]
fn choose(x: u32, y: u32, z: u32) -> u32 {
    ((y ^ z) & x) ^ z
}
#[inline(always)]
fn majority(x: u32, y: u32, z: u32) -> u32 {
    (x & y) | ((x | y) & z)
}
/// Four SHA-256 rounds on `abcd` and `efgh`, with the constants already added to `w`.
#[inline(always)]
pub(crate) fn sha256(abcd: u128, efgh: u128, w: u128) -> (u128, u128) {
    let [mut a, mut b, mut c, mut d] = words(abcd);
    let [mut e, mut f, mut g, mut h] = words(efgh);
    let w = words(w);
    let mut i = 0;
    while i < 4 {
        let w = w[i];
        i += 1;
        let sigma1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let t1 = h.wrapping_add(sigma1).wrapping_add(choose(e, f, g)).wrapping_add(w);
        let sigma0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let t2 = sigma0.wrapping_add(majority(a, b, c));
        (a, b, c, d, e, f, g, h) = (t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g);
    }
    (join([a, b, c, d]), join([e, f, g, h]))
}
#[inline(always)]
fn schedule0(d: u128, n: u128) -> u128 {
    let [w0, w1, w2, w3] = words(d);
    let sigma = |w: u32| w.rotate_right(7) ^ w.rotate_right(18) ^ (w >> 3);
    join([w0.wrapping_add(sigma(w1)), w1.wrapping_add(sigma(w2)), w2.wrapping_add(sigma(w3)), w3.wrapping_add(sigma(n as u32))])
}
#[inline(always)]
fn schedule1(d: u128, n: u128, m: u128) -> u128 {
    let [d0, d1, d2, d3] = words(d);
    let [_, n1, n2, n3] = words(n);
    let [m0, _, m2, m3] = words(m);
    let next =
        |own: u32, seven: u32, two: u32| own.wrapping_add(seven).wrapping_add(two.rotate_right(17) ^ two.rotate_right(19) ^ (two >> 10));
    let (r0, r1) = (next(d0, n1, m2), next(d1, n2, m3));
    join([r0, r1, next(d2, n3, r0), next(d3, m0, r1)])
}

/// The 127-bit product of two polynomials over GF(2), four bits of `b` at a time.
#[inline(always)]
fn multiply(a: u64, b: u64) -> u128 {
    let a = u128::from(a);
    let mut multiples = [0u128; 16];
    let mut i = 1;
    while i < 16 {
        multiples[i] = (multiples[i / 2] << 1) ^ if i % 2 == 1 { a } else { 0 };
        i += 1;
    }
    let (mut product, mut shift) = (0, 64);
    while shift != 0 {
        shift -= 4;
        product = (product << 4) ^ multiples[(b >> shift) as usize & 15];
    }
    product
}

/// What one of these instructions computes from its destination, first and second source.
pub(crate) type Operation = fn(u128, u128, u128) -> u128;
#[rustfmt::skip]
pub(crate) mod op {
    use super::*;
    #[inline(always)] pub(crate) fn aese(d: u128, n: u128, _: u128) -> u128 { substitute::<5>(d ^ n, &BOXES.0) }
    #[inline(always)] pub(crate) fn aesd(d: u128, n: u128, _: u128) -> u128 { substitute::<13>(d ^ n, &BOXES.1) }
    #[inline(always)] pub(crate) fn aesmc(_: u128, n: u128, _: u128) -> u128 { mix(n) }
    #[inline(always)] pub(crate) fn aesimc(_: u128, n: u128, _: u128) -> u128 { unmix(n) }
    #[inline(always)] pub(crate) fn sha1h(_: u128, n: u128, _: u128) -> u128 { u128::from((n as u32).rotate_left(30)) }
    #[inline(always)] pub(crate) fn sha1c(d: u128, n: u128, m: u128) -> u128 { sha1(d, n as u32, m, choose) }
    #[inline(always)] pub(crate) fn sha1p(d: u128, n: u128, m: u128) -> u128 { sha1(d, n as u32, m, |x, y, z| x ^ y ^ z) }
    #[inline(always)] pub(crate) fn sha1m(d: u128, n: u128, m: u128) -> u128 { sha1(d, n as u32, m, majority) }
    #[inline(always)] pub(crate) fn sha1su0(d: u128, n: u128, m: u128) -> u128 { ((d >> 64) | (n << 64)) ^ d ^ m }
    #[inline(always)] pub(crate) fn sha1su1(d: u128, n: u128, _: u128) -> u128 {
        let [a, b, c, d] = words(d ^ (n >> 32));
        join([a.rotate_left(1), b.rotate_left(1), c.rotate_left(1), d.rotate_left(1) ^ a.rotate_left(2)])
    }
    #[inline(always)] pub(crate) fn sha256h(d: u128, n: u128, m: u128) -> u128 { sha256(d, n, m).0 }
    #[inline(always)] pub(crate) fn sha256h2(d: u128, n: u128, m: u128) -> u128 { sha256(n, d, m).1 }
    #[inline(always)] pub(crate) fn sha256su0(d: u128, n: u128, _: u128) -> u128 { schedule0(d, n) }
    #[inline(always)] pub(crate) fn sha256su1(d: u128, n: u128, m: u128) -> u128 { schedule1(d, n, m) }
    #[inline(always)] pub(crate) fn pmull(_: u128, n: u128, m: u128) -> u128 { multiply(n as u64, m as u64) }
    #[inline(always)] pub(crate) fn pmull2(_: u128, n: u128, m: u128) -> u128 { multiply((n >> 64) as u64, (m >> 64) as u64) }
}
/// The operation `ins` performs, if it is one of this extension's encodings.
fn operation(ins: u32) -> Option<Operation> {
    Some(match ins & 0xffff_fc00 {
        0x4e28_4800 => op::aese,
        0x4e28_5800 => op::aesd,
        0x4e28_6800 => op::aesmc,
        0x4e28_7800 => op::aesimc,
        0x5e28_0800 => op::sha1h,
        0x5e28_1800 => op::sha1su1,
        0x5e28_2800 => op::sha256su0,
        _ => match ins & 0xffe0_fc00 {
            0x5e00_0000 => op::sha1c,
            0x5e00_1000 => op::sha1p,
            0x5e00_2000 => op::sha1m,
            0x5e00_3000 => op::sha1su0,
            0x5e00_4000 => op::sha256h,
            0x5e00_5000 => op::sha256h2,
            0x5e00_6000 => op::sha256su1,
            0x0ee0_e000 => op::pmull,
            0x4ee0_e000 => op::pmull2,
            _ => return None,
        },
    })
}
pub(crate) fn decodes(ins: u32) -> bool {
    operation(ins).is_some()
}
/// Executes `ins`; `false` leaves it unsupported without changing any state.
pub(crate) fn execute(ins: u32, v: &mut [u128; 32]) -> bool {
    let Some(operation) = operation(ins) else {
        return false;
    };
    let rd = (ins & 31) as usize;
    v[rd] = operation(v[rd], v[((ins >> 5) & 31) as usize], v[((ins >> 16) & 31) as usize]);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Word, destination before, both sources and destination after, recorded on Armv8 hardware
    /// for `op v0, v1, v2` (or `op v0, v1`).
    const RECORDED: &[(u32, u128, u128, u128, u128)] = &[
        (
            0x4e284820,
            0x8a1fd7ceaef0dc9e1ac2bf080372ac3a,
            0xd8e8b0629d968f4936f886f17cfcbb67,
            0x533cf22e9996883394e5de7c13ef8037,
            0xc380f0917119850ed268ed990033124c,
        ),
        (
            0x4e284820,
            0x63ca2c5db8bee3ac95143ef4871cd66c,
            0x683010f8b98ace718bd3686e836ababd,
            0xceb0c1d435739baf93c47df3f4e6d72d,
            0x7cc650067238ebc1f22dd8b82b18b13e,
        ),
        (
            0x4e284820,
            0xd3d28706b291fc1bf5579d7f0c2cbb0b,
            0xf05fbfc4ea949ff3a25d794721dc25de,
            0xe0ad026974ecbc52b5bb0de847347b2b,
            0x6a670b255b8c079bd85dfb07266b6903,
        ),
        (
            0x4e285820,
            0x6b62172ec51519c1e27c8481fbdd1e3b,
            0x175f7e8223fedb60f0b9e5d091642a5e,
            0xde9ada308830315951b02cb66dee8a41,
            0x5807a8aa01dbd8f1f58b2870393ce4bc,
        ),
        (
            0x4e285820,
            0x954905ef9f7f8942edc5ba86aba57c21,
            0x9ee235a40b3e6d2292d3cc483315ad77,
            0xb8336fc040b0524c50ffe126876b4036,
            0xe2ffaecc9efc0f90e70e51ec6bf808b9,
        ),
        (
            0x4e285820,
            0x06248e2ac27829c938a78d3f7561a97b,
            0xab1a09ba8c3e7b5de9b23d562ba37d82,
            0xd06d94526f2b44894df9b94a973e44cb,
            0x9d2f489618a8fce7b6d119e45198ea69,
        ),
        (
            0x4e286820,
            0xe98b779530de4720287cc7a4a014825b,
            0xa4c390535fc2c5a1dc7a4206b2ab0027,
            0x8c0ba25c063ab2a450f3b3fa92ef8f2f,
            0xf5a9926a411a329091cfd06cbda77357,
        ),
        (
            0x4e286820,
            0x6bff11777c090c6381076438a1d3ed1f,
            0xe206aeaa4e367227b1202337f3576bed,
            0x6e1ef7e053576d954691d601c40948e5,
            0x92350542b1ebd7a0239ca09aed2631d8,
        ),
        (
            0x4e286820,
            0xdd78569ce1c7fbc1ebcc63e0aedee738,
            0x99b6f277b47e1cc1a8b3d8c378a6329a,
            0xe4a83840eab6faf978498b1e63ca2464,
            0xf442d0cc49e6cf777e850ef5d17777a7,
        ),
        (
            0x4e287820,
            0x09da2bbd7ca6f5f64d11c6f6d5552498,
            0x94fb6763ca36aaaa4db1a0f00b776969,
            0xd65f9841f2fef81e8ec35d6d257d776c,
            0x9e6dbb23ccce4fb10ef6a0f4ed4677a0,
        ),
        (
            0x4e287820,
            0x2e41ab4b1ceda3f8a9f6cad1f17c3b46,
            0x1633bce83f98da1e8771c7f58a618d9c,
            0x865d31b3e77ede7db83097d631486d82,
            0xbbecf3d592b5b1f5c61e1509d11e390c,
        ),
        (
            0x4e287820,
            0xa0a196335e37d2ddba5da44cb9c40330,
            0x0b95794acab26e03a25f609ede7328c0,
            0xbf35379efbd147ec682960f83550b074,
            0xe851dbcf580dd696e48c204b4c9330aa,
        ),
        (
            0x5e280820,
            0xbfbaaf9d3e9524695e60855d31a0b537,
            0x7ac593ecf40915f53573b80a0df0a1c0,
            0x9145026679626adbc39fc7daa67a2d80,
            0x000000000000000000000000037c2870,
        ),
        (
            0x5e280820,
            0x0661fe640fed3dad0ec7db114561541f,
            0xa49f42eff6d960947c8a06021c2bbe22,
            0x65b786f0b9c1e9e8e26e9853300ab33d,
            0x000000000000000000000000870aef88,
        ),
        (
            0x5e280820,
            0xb963f8c0ff4c6eac87ada8188f33c81a,
            0x147797ca1ffe5418161e42b323332e5b,
            0xb9c33161e54203c60ea4706b8c5f20f5,
            0x000000000000000000000000c8cccb96,
        ),
        (
            0x5e281820,
            0x8568058756a94090b247179219aad321,
            0x9e5f2808c1a94916c91e566ded42a8bf,
            0x7556d8a43c87cfa73b89c97ffdb446cd,
            0x48021e3c91ecd131e7dcbd08a1690a99,
        ),
        (
            0x5e281820,
            0xdeb6906e89346fd8db831d306ca8d6da,
            0x902ebe2c354863285a5e5a239e76e54b,
            0x087ebd83e11446da2f2f5a1dc2f719be,
            0x66b713393235a3e8dd96fc316ded19f2,
        ),
        (
            0x5e281820,
            0xac4f74a9c90865c373d74a283475a778,
            0x81680f19769d5460fbabf16bc1c89913,
            0x992997a1f1e635899fff370e343120f3,
            0x67e7b11c90c0d5b40a943c909fbcac27,
        ),
        (
            0x5e282820,
            0x44ca4db212ff2a544e7975826dbd9285,
            0x424b3a6656dddc0acc7236dd92fc9a02,
            0xe11862350908a03d82998ee4792f032a,
            0x76c51c7d127b7673af689523bdf0e24a,
        ),
        (
            0x5e282820,
            0x6878e01803c6a44d988b22b5f3ab5582,
            0xec37b5314f4286db14e99b5f337fa548,
            0x840b94816a5870053ce000d95f808857,
            0xe7d3e75409a09c2acbf73be5a43869b3,
        ),
        (
            0x5e282820,
            0xed312f26ca3a1fa5919dfea80db63819,
            0xaf192ad79bc8c45f4fe30149a4555a01,
            0x298d3ef57c37a76448d718566df7ca66,
            0x2e739807e5f01c9b66d843ed4a70d868,
        ),
        (
            0x5e020020,
            0x2f0c4c27e544a2dc9e980c71d4317817,
            0xbcce958c8d13c0610bc5aa454826ba7f,
            0x37df9b6eca0fa0a17124c55267f021db,
            0xb6d287ea1bb6626c8031979e5d8d69ff,
        ),
        (
            0x5e020020,
            0x75d3ce39ff6d9be71bed024188836645,
            0xa4beaff699049fdb500bdd8650d69750,
            0xd5b8f21ecc9a1b7504a6b87596c782b5,
            0xdde2ac4bb8f0218fa68a50c9afdf296d,
        ),
        (
            0x5e020020,
            0x1ccf8ab400e1615cadebbd903fdb9bf5,
            0x2fbfbec0121087e1303bc8441229de94,
            0x3e01d19f216a841253443c217de1e528,
            0xe71919650a06d94d55377ae87869a1fa,
        ),
        (
            0x5e021020,
            0x126adfecb60d5f68ee095619b90d21f5,
            0xb19c6c0276001c6086aa87c736d7d255,
            0xebb02b5ba8c63ac2d9b0d73ef7106703,
            0x267ed3ab2801edf6ec04e895d009bfac,
        ),
        (
            0x5e021020,
            0x44ff73d7528bd94d3e54ab04dd7ed15a,
            0x1553098f55b89eefa77e853088c1ee52,
            0xc7ffa32c475e744bfd40e7bc1d7afc53,
            0x9f8dc5e72260dc8e91561db2a3a987c8,
        ),
        (
            0x5e021020,
            0xd687ff71f1e6b094177849735e51613a,
            0x06cdac7c49d9532a6f7aded31026e09d,
            0x34ca741c90112aa0551c22e0af439b9d,
            0xee6bea86b300ca6eee42f296790374c7,
        ),
        (
            0x5e022020,
            0x74e86225e3625133ceb3ce190835d86e,
            0x92d6c4a9b8c641da416bcc0c267cca3a,
            0xdef331b5ae9494e378ad087503a92ae2,
            0x85f0d1439248b760c9e00d6d0fc2a7f7,
        ),
        (
            0x5e022020,
            0xfb16542ec24fb8329e200848f0183c5c,
            0x9629f0cff743ead70ed61dcc698208ba,
            0xb7ae850ab73d432992b0d053260e6590,
            0x9b27848400e467b8184ed96d04194343,
        ),
        (
            0x5e022020,
            0x14b04a362af7d8ed3efb81d3717d3ad1,
            0x5e2431b7d4ce097bde3b997746d16401,
            0x41f0c189436d1fa569555b07fdacc589,
            0xecc6532b134bcd0af36aca4fcb584223,
        ),
        (
            0x5e023020,
            0xdf976ffe47cba09386868d9a98b4c001,
            0x1fc9dd4267989c0b4eb9109f6334d5d1,
            0x7a56806baae05318227b09694b607869,
            0xeb78ff0a8e1f265a7b6aeb0d941f18fb,
        ),
        (
            0x5e023020,
            0xfba458efb93edd653027fa085f06ef53,
            0x927c9999e19aa9279ed806481add6934,
            0x01cf61be697682fbc739dd219c545a67,
            0x64b33f19ca9536aa0cba7fc67a6c6851,
        ),
        (
            0x5e023020,
            0xac57c829a6179384a4f7bd9485e17096,
            0x43275b1b7e21d4fe968eaf57e61fcf88,
            0xdaf4ae83e44f4a9c93275ca488b9409f,
            0xe02dc9fda44716909b872919ab4fa38d,
        ),
        (
            0x5e024020,
            0x08ffc756a38dced3bd653d0ab7ef1e30,
            0x8327dbc1d5a6f35f69a02f36a60164c6,
            0x6707fe9b853248dfae5893b576af2f80,
            0x06704189985229ea6e7f2158423af2f0,
        ),
        (
            0x5e024020,
            0x097b2e3b07ba63c871c325bf2edaf1f5,
            0xbd0e5c2810610e9f043e1c8f5e84aba8,
            0xd1fc38ca63ef0f770bcd2ca9eab81238,
            0x1a021121a32bdd458ab977c54dcdc5d7,
        ),
        (
            0x5e024020,
            0x5794bff51acff2af2bb35f6e3ade81e6,
            0xcec9a20a3119a407f28ec7b303864c75,
            0xcf875293d97f53e0dca50266632acca7,
            0x347e68b139300df14f47b54fb02c92cf,
        ),
        (
            0x5e025020,
            0x440fc58a7f1c8c623220bea5c62c3cf2,
            0xcc4601b654badbad84394c620dfe4a26,
            0x71b079085f572b51e633ca0a5b5673fe,
            0xea3b03f540c840a3d928dcf36d68434b,
        ),
        (
            0x5e025020,
            0x6e0760839136f0408c71d18a093a1efc,
            0x47bb76b9c3d3571f112cb7df695e2f12,
            0xf76877629bc207919a308ffe09be0827,
            0x0a60812703f4859a64d88de7c22a5586,
        ),
        (
            0x5e025020,
            0x61d0431659300ab1954f126285a55dd5,
            0x8fd1caf6439aa2e86829e42608780b3a,
            0x48ae2379be368c8a876e61ce4ed5505c,
            0x5b953be6d940fe904a56226016bdea76,
        ),
        (
            0x5e026020,
            0x07219baa2ffc06491788da06444bd86b,
            0x02f39e5a0c78506c2ab9aa58208b8795,
            0x007e0524206033b67038d6175f1789b8,
            0x82a527910173c0f6e637ca238eab4ef3,
        ),
        (
            0x5e026020,
            0x9b23788f09fc3194357266c3a19530ff,
            0xde62c1e668a4680de334494ec7793cdf,
            0xd1caa0cec05c6e76990e47e098ad8c7e,
            0x2a33622c5a5a0f76a2618f443f8f298b,
        ),
        (
            0x5e026020,
            0x78f31fd814c0a32446c42ab7b2db74be,
            0xdaaaaf11373aadd814ebc3e0d23bd340,
            0x86c6d3df1ce6553f39c41511ba8ecc67,
            0xd992a039867092d531b45a9ea8068d18,
        ),
        (
            0x0ee2e020,
            0xc9bbf9da91ad3d72e78d7942392e7e35,
            0xfff2a67728f803d3129ec899a6401e83,
            0x261d880493ba388733a130d353d989bc,
            0x03469b96558e2b16b7e4cbb5fe4decc4,
        ),
        (
            0x0ee2e020,
            0x2c371621c601e81159e58601dfc7eab6,
            0xc5a8ec4c2819d63107a92b1847d5ccc4,
            0x6af60aa5d60927919511fad9569d0cf3,
            0x03b7750048ea627288ad39d246ef628c,
        ),
        (
            0x0ee2e020,
            0x6a40b5d64236a8969b6346c5d2aaec95,
            0x8dfa71a5d3b4a149d704e58f35389ef4,
            0x19da619935c0a858af782a1e5e5fad13,
            0x75db23d1ba5a9a67682090ebeb5a485c,
        ),
        (
            0x4ee2e020,
            0xc741aca93d4b94bd3a1a3a5b7a0be3ac,
            0xf1a9fc6c3d9352d9077856cdebdc63a5,
            0xc7c36772288598dc92ed3f91d0e90ed2,
            0x462f50049e94a9c9cc2ebd07f575f2fc,
        ),
        (
            0x4ee2e020,
            0x8d9ab202207eb865535705b8006c6f53,
            0xdf0cd48205a8c6cd330ff1a764e87b2a,
            0xbe3f1755456e487cc25cbc3ead835aa7,
            0x7dbf8a05621dfac8f1e6fb24bae3036c,
        ),
        (
            0x4ee2e020,
            0x8de2f6d2a3ce890fb18b2cf6731adf3b,
            0x27e5aa9cd1dcd117372a4025e666ff49,
            0x2407d013a9c692403c5a8dba20522f02,
            0x0463cc36599279575656dc4b8c3e9bc0,
        ),
    ];
    #[test]
    fn results_match_hardware() {
        for &(ins, d, n, m, expected) in RECORDED {
            let mut v = [0; 32];
            (v[0], v[1], v[2]) = (d, n, m);
            assert!(decodes(ins) && execute(ins, &mut v), "{ins:08x}");
            assert_eq!(v[0], expected, "{ins:08x} {d:032x} {n:032x} {m:032x}");
            assert_eq!((v[1], v[2]), (n, m));
        }
    }
}
