use crate::protocol::CLIPBOARD_LIMIT;
use anyhow::Result;

pub fn read_text() -> Result<Option<String>> {
    let mut cb = arboard::Clipboard::new()?;
    match cb.get_text() {
        Ok(text) if !text.is_empty() && text.len() <= CLIPBOARD_LIMIT => Ok(Some(text)),
        Ok(_) => Ok(None),
        Err(_) => Ok(None),
    }
}

pub fn write_text(text: &str) -> Result<()> {
    if text.len() > CLIPBOARD_LIMIT {
        return Ok(());
    }
    let mut cb = arboard::Clipboard::new()?;
    cb.set_text(text.to_string())?;
    Ok(())
}
