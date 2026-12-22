//! An identity provider on 127.0.0.1 that does what a test tells it to. It
//! writes and signs its tokens by hand, not with the crates that check them.

#![allow(dead_code)]

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::encoding::{AsDer, PublicKeyX509Der};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{KeyPair as RsaKeyPair, KeySize};
use aws_lc_rs::signature::{
    self, ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, Ed25519KeyPair, KeyPair, RsaEncoding, RsaPublicKeyComponents,
};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ironwire_web::{AppError, Config, HeaderMap, IntoResponse, Json, Query, Response, Router, Server, StatusCode, get, post};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;

pub const AUDIENCE: &str = "items-api";
pub const CLIENT: &str = "items-web";
pub const SECRET: &str = "client-secret-that-no-log-may-have";

pub fn b64(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

pub enum Signer {
    Rsa(RsaKeyPair),
    Ec(EcdsaKeyPair),
    Ed(Ed25519KeyPair),
}

/// A key pair with its ID.
pub struct Key {
    pub id: String,
    pub signer: Signer,
}

impl Key {
    pub fn rsa(id: &str) -> Key {
        Key { id: id.to_string(), signer: Signer::Rsa(RsaKeyPair::generate(KeySize::Rsa2048).unwrap()) }
    }

    pub fn ec(id: &str) -> Key {
        let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
        Key { id: id.to_string(), signer: Signer::Ec(pair) }
    }

    pub fn ed(id: &str) -> Key {
        Key { id: id.to_string(), signer: Signer::Ed(Ed25519KeyPair::generate().unwrap()) }
    }

    /// The public key as a JWK.
    pub fn jwk(&self) -> Value {
        let mut jwk = match &self.signer {
            Signer::Rsa(pair) => {
                let public = RsaPublicKeyComponents::<Vec<u8>>::from(pair.public_key());
                json!({"kty": "RSA", "n": b64(&public.n), "e": b64(&public.e)})
            }
            Signer::Ec(pair) => {
                // 4, x, y.
                let public = pair.public_key().as_ref();
                json!({"kty": "EC", "crv": "P-256", "x": b64(&public[1..33]), "y": b64(&public[33..65])})
            }
            Signer::Ed(pair) => json!({"kty": "OKP", "crv": "Ed25519", "x": b64(pair.public_key().as_ref())}),
        };
        jwk["kid"] = json!(self.id);
        jwk["use"] = json!("sig");
        jwk
    }

    /// The public key in the forms that an attacker can have it in.
    pub fn public_forms(&self) -> Vec<Vec<u8>> {
        let Signer::Rsa(pair) = &self.signer else { panic!("not an RSA key") };
        let public = pair.public_key();
        let der = AsDer::<PublicKeyX509Der>::as_der(public).unwrap().as_ref().to_vec();
        let text = STANDARD.encode(&der);
        let lines: Vec<&str> = text.as_bytes().chunks(64).map(|it| std::str::from_utf8(it).unwrap()).collect();
        let pem = format!("-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n", lines.join("\n"));
        let modulus = self.jwk()["n"].as_str().unwrap().to_string();
        let raw = URL_SAFE_NO_PAD.decode(&modulus).unwrap();
        vec![der, public.as_ref().to_vec(), pem.trim_end().into(), pem.into(), modulus.into(), raw]
    }

    fn sign(&self, algorithm: &str, message: &[u8]) -> Vec<u8> {
        let random = SystemRandom::new();
        match &self.signer {
            Signer::Rsa(pair) => {
                let encoding: &'static dyn RsaEncoding = match algorithm {
                    "RS256" => &signature::RSA_PKCS1_SHA256,
                    "RS512" => &signature::RSA_PKCS1_SHA512,
                    "PS256" => &signature::RSA_PSS_SHA256,
                    _ => panic!("no {algorithm} here"),
                };
                let mut out = vec![0; pair.public_modulus_len()];
                pair.sign(encoding, &random, message, &mut out).unwrap();
                out
            }
            Signer::Ec(pair) => pair.sign(&random, message).unwrap().as_ref().to_vec(),
            Signer::Ed(pair) => pair.sign(message).as_ref().to_vec(),
        }
    }

    pub fn token(&self, algorithm: &str, claims: &Value) -> String {
        self.token_with(&json!({"typ": "JWT", "alg": algorithm, "kid": self.id}), algorithm, claims)
    }

    /// A token whose head can say something else than how it is signed.
    pub fn token_with(&self, head: &Value, algorithm: &str, claims: &Value) -> String {
        let message = format!("{}.{}", b64(head.to_string()), b64(claims.to_string()));
        let signature = b64(self.sign(algorithm, message.as_bytes()));
        format!("{message}.{signature}")
    }
}

pub fn hmac_token(head: &Value, secret: &[u8], claims: &Value) -> String {
    let message = format!("{}.{}", b64(head.to_string()), b64(claims.to_string()));
    let key = aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, secret);
    let signature = b64(aws_lc_rs::hmac::sign(&key, message.as_bytes()));
    format!("{message}.{signature}")
}

/// What somebody who signs in is waiting for.
struct Grant {
    challenge: String,
    nonce: String,
}

type ChangeClaims = Box<dyn Fn(&mut Map<String, Value>) + Send>;
type ChangeToken = Box<dyn Fn(String) -> String + Send>;

/// What the provider does. A test changes it.
pub struct Behaviour {
    pub keys: Vec<Arc<Key>>,
    /// Signs new ID tokens, with this algorithm.
    pub signing: (Arc<Key>, &'static str),
    /// Other entries of the JWKS.
    pub extra_keys: Vec<Value>,
    /// Changes the claims of an ID token before it is signed.
    pub change_claims: Option<ChangeClaims>,
    /// Replaces an ID token after it is signed.
    pub change_token: Option<ChangeToken>,
    pub keys_are_down: bool,
    /// How long it takes to answer a token request.
    pub token_delay: Duration,
    /// Answers token requests with this status, as a gateway whose server is away.
    pub token_status: Option<StatusCode>,
    pub token_lifetime: Option<u64>,
    /// Every secret that has been given out or taken in.
    pub secrets: Vec<String>,
    /// The token requests, as they came.
    pub token_requests: Vec<HashMap<String, String>>,
    /// What it says about access tokens. It does not know any others.
    pub known_tokens: HashMap<String, Value>,
    /// Answers introspection with this instead.
    pub introspection: Option<(StatusCode, &'static str)>,
    /// More that it says about itself.
    pub more_metadata: Map<String, Value>,
    /// The refresh tokens that are good now. It gives out some if there are any,
    /// and each works once.
    pub refresh_tokens: Option<Vec<String>>,
    /// They work as often as somebody likes, so it gives out no new ones.
    pub refresh_tokens_stay: bool,
    /// Gives out an ID token for a refresh token too, after this change.
    pub renewed_claims: Option<ChangeClaims>,
    /// Says in its answers who it is.
    pub names_itself: bool,
    grants: HashMap<String, Grant>,
}

pub struct Provider {
    pub url: String,
    pub behaviour: Mutex<Behaviour>,
    pub key_requests: AtomicUsize,
    pub introspections: AtomicUsize,
    /// All token requests, good or bad; those in flight; and the most of these.
    pub token_load: [AtomicUsize; 3],
}

fn random() -> String {
    let mut bytes = [0; 24];
    aws_lc_rs::rand::fill(&mut bytes).unwrap();
    b64(bytes)
}

impl Provider {
    pub async fn start() -> Arc<Provider> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let key = Arc::new(Key::rsa("first"));
        let behaviour = Behaviour {
            keys: vec![key.clone()],
            signing: (key, "RS256"),
            extra_keys: Vec::new(),
            change_claims: None,
            change_token: None,
            keys_are_down: false,
            token_delay: Duration::ZERO,
            token_status: None,
            token_lifetime: Some(300),
            secrets: vec![SECRET.to_string()],
            token_requests: Vec::new(),
            known_tokens: HashMap::new(),
            introspection: None,
            more_metadata: Map::new(),
            names_itself: false,
            refresh_tokens: None,
            refresh_tokens_stay: false,
            renewed_claims: None,
            grants: HashMap::new(),
        };
        let provider = Arc::new(Provider {
            url: format!("http://{}", listener.local_addr().unwrap()),
            behaviour: Mutex::new(behaviour),
            key_requests: AtomicUsize::new(0),
            introspections: AtomicUsize::new(0),
            token_load: Default::default(),
        });
        let [a, b, c, d, e] = std::array::from_fn(|_| provider.clone());
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(move || std::future::ready(Json(a.metadata()))))
            .route("/jwks", get(move || std::future::ready(b.jwks())))
            .route("/authorize", get(move |Query(query)| std::future::ready(c.authorize(&query))))
            .route("/token", post(move |headers: HeaderMap, body: String| {
                let (provider, delay) = (d.clone(), d.behaviour.lock().unwrap().token_delay);
                async move {
                    let [all, now, most] = &provider.token_load;
                    all.fetch_add(1, Ordering::SeqCst);
                    most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    tokio::time::sleep(delay).await;
                    now.fetch_sub(1, Ordering::SeqCst);
                    let status = provider.behaviour.lock().unwrap().token_status;
                    match status {
                        Some(status) => (status, "<h1>Sorry</h1>").into_response(),
                        None if body.contains("grant_type=refresh_token") => provider.refresh(&headers, &body),
                        None => provider.token(&headers, &body).into_response(),
                    }
                }
            }))
            .route("/introspect", post(move |headers: HeaderMap, body: String| {
                let (provider, delay) = (e.clone(), e.behaviour.lock().unwrap().token_delay);
                async move {
                    provider.introspections.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(delay).await;
                    provider.introspect(&headers, &body)
                }
            }))
            .with_state(());
        let config = Config { access_log: false, ..Config::default() };
        tokio::spawn(Server::new(app, config).serve(listener, std::future::pending()));
        provider
    }

    pub fn change(&self, change: impl FnOnce(&mut Behaviour)) {
        change(&mut self.behaviour.lock().unwrap());
    }

    pub fn key(&self) -> Arc<Key> {
        self.behaviour.lock().unwrap().signing.0.clone()
    }

    pub fn key_requests(&self) -> usize {
        self.key_requests.load(Ordering::SeqCst)
    }

    pub fn jwks_url(&self) -> String {
        format!("{}/jwks", self.url)
    }

    /// The claims of a good access token.
    pub fn claims(&self) -> Value {
        json!({
            "iss": self.url, "aud": AUDIENCE, "sub": "user-1", "exp": now() + 300, "iat": now(), "roles": ["USER"],
        })
    }

    pub fn token_calls(&self) -> usize {
        self.token_load[0].load(Ordering::SeqCst)
    }

    fn introspect(&self, headers: &HeaderMap, body: &str) -> Response {
        let basic = format!("Basic {}", STANDARD.encode(format!("{CLIENT}:{SECRET}")));
        if headers.get("authorization").and_then(|it| it.to_str().ok()) != Some(&*basic) {
            return (StatusCode::UNAUTHORIZED, Json(json!({"error": "invalid_client"}))).into_response();
        }
        let behaviour = self.behaviour.lock().unwrap();
        if let Some(answer) = behaviour.introspection {
            return answer.into_response();
        }
        let token = body.split('&').find_map(|it| it.strip_prefix("token=")).unwrap_or_default();
        Json(behaviour.known_tokens.get(token).cloned().unwrap_or(json!({"active": false}))).into_response()
    }

    fn metadata(&self) -> Value {
        let url = &self.url;
        let mut metadata = json!({
            "issuer": url,
            "authorization_endpoint": format!("{url}/authorize"),
            "token_endpoint": format!("{url}/token"),
            "jwks_uri": format!("{url}/jwks"),
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            // Also what no application should accept.
            "id_token_signing_alg_values_supported": ["RS256", "HS256", "none"],
        });
        metadata.as_object_mut().unwrap().extend(self.behaviour.lock().unwrap().more_metadata.clone());
        metadata
    }

    fn jwks(&self) -> Result<Json<Value>, AppError> {
        self.key_requests.fetch_add(1, Ordering::SeqCst);
        let behaviour = self.behaviour.lock().unwrap();
        if behaviour.keys_are_down {
            return Err(AppError::new(StatusCode::BAD_GATEWAY));
        }
        let keys = behaviour.keys.iter().map(|it| it.jwk()).chain(behaviour.extra_keys.iter().cloned());
        Ok(Json(json!({ "keys": keys.collect::<Vec<_>>() })))
    }

    fn authorize(&self, query: &HashMap<String, String>) -> impl IntoResponse + use<> {
        assert_eq!(query["response_type"], "code");
        assert_eq!(query["client_id"], CLIENT);
        assert_eq!(query["code_challenge_method"], "S256");
        assert!(query["scope"].split(' ').any(|it| it == "openid"));
        assert!(query["state"].len() >= 43 && query["nonce"].len() >= 43);
        let code = random();
        let grant = Grant { challenge: query["code_challenge"].clone(), nonce: query["nonce"].clone() };
        let mut behaviour = self.behaviour.lock().unwrap();
        behaviour.secrets.extend([code.clone(), query["state"].clone(), query["nonce"].clone()]);
        behaviour.grants.insert(code.clone(), grant);
        let mut to = format!("{}?code={code}&state={}", query["redirect_uri"], query["state"]);
        if behaviour.names_itself {
            to += &format!("&iss={}", self.url);
        }
        (StatusCode::FOUND, [("location", to)], ())
    }

    fn refresh(&self, headers: &HeaderMap, body: &str) -> Response {
        let refused = |why: &str| (StatusCode::BAD_REQUEST, Json(json!({"error": why}))).into_response();
        let basic = format!("Basic {}", STANDARD.encode(format!("{CLIENT}:{SECRET}")));
        if headers.get("authorization").and_then(|it| it.to_str().ok()) != Some(&*basic) {
            return refused("invalid_client");
        }
        let token = body.split('&').find_map(|it| it.strip_prefix("refresh_token=")).unwrap_or_default();
        let mut behaviour = self.behaviour.lock().unwrap();
        let tokens = behaviour.refresh_tokens.get_or_insert_default();
        let Some(at) = tokens.iter().position(|it| it == token) else {
            // As real ones do: somebody has stolen it, so nobody gets any more.
            tokens.clear();
            return refused("invalid_grant");
        };
        let (access, refresh) = (random(), random());
        let mut answer = json!({"access_token": access, "token_type": "Bearer"});
        behaviour.secrets.extend([access, refresh.clone()]);
        if !behaviour.refresh_tokens_stay {
            behaviour.refresh_tokens.get_or_insert_default()[at] = refresh.clone();
            answer["refresh_token"] = json!(refresh);
        }
        if let Some(lifetime) = behaviour.token_lifetime {
            answer["expires_in"] = json!(lifetime);
        }
        if let Some(change) = &behaviour.renewed_claims {
            let mut claims = json!({
                "iss": self.url, "aud": CLIENT, "sub": "user-1", "exp": now() + 300, "iat": now(),
                "email": "new@example.com", "realm_access": {"roles": ["OTHER"]},
            });
            change(claims.as_object_mut().unwrap());
            answer["id_token"] = json!(behaviour.signing.0.token(behaviour.signing.1, &claims));
        }
        Json(answer).into_response()
    }

    fn token(&self, headers: &HeaderMap, body: &str) -> Result<Json<Value>, AppError> {
        // The values here are base64 or simple words, but for the URL.
        let decode = |it: &str| it.replace("%3A", ":").replace("%2F", "/").replace('+', " ");
        let form: HashMap<String, String> =
            body.split('&').filter_map(|it| it.split_once('=')).map(|(k, v)| (decode(k), decode(v))).collect();
        let refused = || AppError::bad_request("invalid_grant");
        let basic = format!("Basic {}", STANDARD.encode(format!("{CLIENT}:{SECRET}")));
        if headers.get("authorization").and_then(|it| it.to_str().ok()) != Some(&*basic) {
            return Err(AppError::new(StatusCode::UNAUTHORIZED));
        }
        let mut behaviour = self.behaviour.lock().unwrap();
        behaviour.token_requests.push(form.clone());
        let access_token = random();
        behaviour.secrets.push(access_token.clone());
        let mut answer = json!({"access_token": access_token, "token_type": "Bearer"});
        if let Some(lifetime) = behaviour.token_lifetime {
            answer["expires_in"] = json!(lifetime);
        }
        if form["grant_type"] == "client_credentials" {
            return Ok(Json(answer));
        }
        if let Some(tokens) = &mut behaviour.refresh_tokens {
            let token = random();
            tokens.push(token.clone());
            behaviour.secrets.push(token.clone());
            answer["refresh_token"] = json!(token);
        }
        let grant = behaviour.grants.remove(&form["code"]).ok_or_else(refused)?;
        behaviour.secrets.push(form["code_verifier"].clone());
        if b64(digest(&SHA256, form["code_verifier"].as_bytes())) != grant.challenge {
            return Err(refused());
        }
        let half = b64(&digest(&SHA256, access_token.as_bytes()).as_ref()[..16]);
        let mut claims = json!({
            "iss": self.url, "aud": CLIENT, "sub": "user-1", "exp": now() + 300, "iat": now(), "at_hash": half,
            "nonce": grant.nonce, "email": "user@example.com", "realm_access": {"roles": ["ADMIN"]},
        });
        if let Some(change) = &behaviour.change_claims {
            change(claims.as_object_mut().unwrap());
        }
        let (key, algorithm) = &behaviour.signing;
        let mut token = key.token(algorithm, &claims);
        if let Some(change) = &behaviour.change_token {
            token = change(token);
        }
        answer["id_token"] = json!(token);
        // The parts too: a log could have just one.
        behaviour.secrets.extend(token.split('.').filter(|it| it.len() > 20).map(str::to_string));
        Ok(Json(answer))
    }
}
