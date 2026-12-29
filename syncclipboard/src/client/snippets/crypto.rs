use anyhow::{Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Serialize, de::DeserializeOwned};

pub(super) type Key = [u8; 32];
fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("系统随机数不可用"))?;
    Ok(bytes)
}
pub fn recovery_code() -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(random::<32>()?))
}
pub(super) fn parse(code: &str) -> Result<Key> {
    URL_SAFE_NO_PAD
        .decode(code.trim())?
        .try_into()
        .map_err(|_| anyhow!("恢复码长度不正确"))
}
fn cipher(key: &Key) -> aead::LessSafeKey {
    aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, key).expect("固定长度 AES 密钥"),
    )
}
pub(super) fn seal(key: &Key, label: &str, data: &impl Serialize) -> Result<Vec<u8>> {
    let nonce = random::<12>()?;
    let mut bytes = serde_json::to_vec(data)?;
    cipher(key)
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(label.as_bytes()),
            &mut bytes,
        )
        .map_err(|_| anyhow!("文本库加密失败"))?;
    Ok([nonce.as_slice(), &bytes].concat())
}
pub(super) fn open<T: DeserializeOwned>(key: &Key, label: &str, mut data: Vec<u8>) -> Result<T> {
    ensure!(data.len() >= 28, "文本库密文不完整");
    let (nonce, bytes) = data.split_at_mut(12);
    let clear = cipher(key)
        .open_in_place(
            aead::Nonce::assume_unique_for_key(nonce.try_into().unwrap()),
            aead::Aad::from(label.as_bytes()),
            bytes,
        )
        .map_err(|_| anyhow!("恢复码不匹配或文本库校验失败"))?;
    Ok(serde_json::from_slice(clear)?)
}

#[cfg(windows)]
pub(super) fn device_key(input: &[u8], protect: bool) -> Result<Vec<u8>> {
    use windows::Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    let src = CRYPT_INTEGER_BLOB {
        cbData: input.len().try_into()?,
        pbData: input.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // DPAPI 使用当前 Windows 用户，输出缓冲区由 LocalFree 释放。
    unsafe {
        if protect {
            CryptProtectData(
                &src,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )?;
        } else {
            CryptUnprotectData(
                &src,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )?;
        }
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData.cast())));
        Ok(bytes)
    }
}
#[cfg(not(windows))]
pub(super) fn device_key(_: &[u8], _: bool) -> Result<Vec<u8>> {
    anyhow::bail!("文本库设备授权需要 Windows")
}
