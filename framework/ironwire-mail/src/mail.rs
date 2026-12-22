//! What is sent.

use crate::MailError;
use lettre::message::header::ContentType;
use lettre::message::{Attachment, Mailbox, MultiPart, SinglePart};
use lettre::{Address, Message};
use std::fmt;

/// Who gets a mail: an address, or `(name, address)`.
#[derive(Clone)]
pub struct Recipient {
    name: Option<String>,
    address: String,
}

impl From<&str> for Recipient {
    fn from(address: &str) -> Recipient {
        Recipient { name: None, address: address.to_string() }
    }
}

impl From<&String> for Recipient {
    fn from(address: &String) -> Recipient {
        Recipient::from(address.as_str())
    }
}

impl From<(&str, &str)> for Recipient {
    fn from((name, address): (&str, &str)) -> Recipient {
        Recipient { name: Some(name.to_string()), address: address.to_string() }
    }
}

impl Recipient {
    /// The address is one address and nothing else: a list, or a name with it, is an error.
    fn mailbox(&self) -> Result<Mailbox, MailError> {
        let address: Address = self.address.parse().map_err(|_| MailError::Address)?;
        Ok(Mailbox::new(self.name.clone(), address))
    }
}

#[derive(Clone)]
struct File {
    name: String,
    kind: String,
    content: Vec<u8>,
}

/// A mail. What a client sent can be in any part of it: no text makes another header or
/// another recipient. In `html`, escaping is up to you.
///
/// Its `Message-ID` is made with it, so that the same `Mail` sent twice can be known.
#[derive(Clone)]
pub struct Mail {
    id: u128,
    to: Vec<Recipient>,
    cc: Vec<Recipient>,
    bcc: Vec<Recipient>,
    reply_to: Option<Recipient>,
    subject: String,
    text: Option<String>,
    html: Option<String>,
    files: Vec<File>,
}

impl fmt::Debug for Mail {
    /// Without what it says and to whom.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Mail({:032x})", self.id)
    }
}

impl Mail {
    pub fn to(recipient: impl Into<Recipient>) -> Mail {
        Mail {
            id: rand::random(),
            to: vec![recipient.into()],
            cc: Vec::new(),
            bcc: Vec::new(),
            reply_to: None,
            subject: String::new(),
            text: None,
            html: None,
            files: Vec::new(),
        }
    }

    /// One more, whom all others see.
    pub fn and_to(mut self, recipient: impl Into<Recipient>) -> Mail {
        self.to.push(recipient.into());
        self
    }

    /// One who gets a copy, whom all others see.
    pub fn cc(mut self, recipient: impl Into<Recipient>) -> Mail {
        self.cc.push(recipient.into());
        self
    }

    /// One who gets a copy, whom nobody sees.
    pub fn bcc(mut self, recipient: impl Into<Recipient>) -> Mail {
        self.bcc.push(recipient.into());
        self
    }

    /// Who gets the answers, instead of the one who sends.
    pub fn reply_to(mut self, recipient: impl Into<Recipient>) -> Mail {
        self.reply_to = Some(recipient.into());
        self
    }

    pub fn subject(mut self, subject: impl Into<String>) -> Mail {
        self.subject = subject.into();
        self
    }

    pub fn text(mut self, text: impl Into<String>) -> Mail {
        self.text = Some(text.into());
        self
    }

    /// The same as `text`, for those who can show it. Give both.
    pub fn html(mut self, html: impl Into<String>) -> Mail {
        self.html = Some(html.into());
        self
    }

    /// A file, with its type, such as `application/pdf`.
    pub fn attach(mut self, name: impl Into<String>, kind: impl Into<String>, content: impl Into<Vec<u8>>) -> Mail {
        self.files.push(File { name: name.into(), kind: kind.into(), content: content.into() });
        self
    }

    pub(crate) fn message(&self, from: &Mailbox) -> Result<Message, MailError> {
        let id = format!("<{:032x}@{}>", self.id, from.email.domain());
        let mut builder = Message::builder().from(from.clone()).message_id(Some(id)).subject(&*self.subject);
        for one in &self.to {
            builder = builder.to(one.mailbox()?);
        }
        for one in &self.cc {
            builder = builder.cc(one.mailbox()?);
        }
        for one in &self.bcc {
            builder = builder.bcc(one.mailbox()?);
        }
        if let Some(one) = &self.reply_to {
            builder = builder.reply_to(one.mailbox()?);
        }
        let body = match (&self.text, &self.html) {
            (Some(text), Some(html)) => Body::Many(MultiPart::alternative_plain_html(text.clone(), html.clone())),
            (Some(text), None) => Body::One(SinglePart::plain(text.clone())),
            (None, Some(html)) => Body::One(SinglePart::html(html.clone())),
            (None, None) => return Err(MailError::Mail("it has no text")),
        };
        let message = if self.files.is_empty() {
            match body {
                Body::One(part) => builder.singlepart(part),
                Body::Many(parts) => builder.multipart(parts),
            }
        } else {
            let mut mixed = match body {
                Body::One(part) => MultiPart::mixed().singlepart(part),
                Body::Many(parts) => MultiPart::mixed().multipart(parts),
            };
            for file in &self.files {
                let kind = ContentType::parse(&file.kind).map_err(|_| MailError::Mail("the type of a file is none"))?;
                mixed = mixed.singlepart(Attachment::new(file.name.clone()).body(file.content.clone(), kind));
            }
            builder.multipart(mixed)
        };
        message.map_err(|_| MailError::Mail("it cannot be written"))
    }
}

enum Body {
    One(SinglePart),
    Many(MultiPart),
}
