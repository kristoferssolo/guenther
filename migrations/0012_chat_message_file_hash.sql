-- SHA-256 (hex) of a sticker or animation file read from a Telegram Desktop
-- export, which carries no Telegram file ids. It groups repeats of imported
-- files, and names the copy stored for the Mini App.
ALTER TABLE chat_messages
ADD COLUMN file_hash TEXT;
