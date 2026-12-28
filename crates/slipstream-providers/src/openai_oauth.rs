use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const DYNAMIC_AGENT_CLIENT_ID: &str = "dynamic_agent_client";
pub const CHATGPT_DIRECT_TOKEN_SCOPE: &str = "chatgpt.tokens.use.direct";
pub const OPENAI_AUTH_ENDPOINT: &str = "https://auth.openai.com/oauth/authorize";
pub const OPENAI_RESOURCE_INDICATOR: &str = "https://api.openai.com/v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DynamicOAuthRequest {
    pub authorization_url: String,
    pub code_verifier: String,
    pub code_challenge_s256: String,
    pub state: String,
    pub nonce: String,
    pub redirect_uri: String,
    pub ext_agent_host_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssuedChatGptTokens {
    /// Unique `client_id` minted and bound to the user/workspace upon dynamic OAuth callback.
    pub bound_client_id: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in_seconds: u64,
    pub granted_scopes: Vec<String>,
}

/// Builds OpenAI's official "Sign in with ChatGPT" Dynamic OAuth 2.0 PKCE URL for open-source
/// local tools (`client_id=dynamic_agent_client`, scope `chatgpt.tokens.use.direct`).
pub fn build_chatgpt_dynamic_oauth_request(
    loopback_callback_port: u16,
    persistent_host_uuid: Uuid,
) -> DynamicOAuthRequest {
    let verifier_seed = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let mut sha = Sha256::new();
    sha.update(verifier_seed.as_bytes());
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha.finalize());

    let state = Uuid::new_v4().simple().to_string();
    let nonce = Uuid::new_v4().simple().to_string();
    let redirect_uri = format!("http://127.0.0.1:{loopback_callback_port}/oauth/callback");
    let ext_agent_host_id = format!("urn:uuid:{persistent_host_uuid}");
    let scopes = format!("openid profile email offline_access {CHATGPT_DIRECT_TOKEN_SCOPE}");

    let authorization_url = format!(
        "{OPENAI_AUTH_ENDPOINT}?response_type=code\
         &client_id={DYNAMIC_AGENT_CLIENT_ID}\
         &redirect_uri={}\
         &scope={}\
         &code_challenge={challenge}\
         &code_challenge_method=S256\
         &state={state}\
         &nonce={nonce}\
         &agent_name_hint=Slipstream\
         &ext_agent_host_id={}\
         &resource={}",
        percent_encode(&redirect_uri),
        percent_encode(&scopes),
        percent_encode(&ext_agent_host_id),
        percent_encode(OPENAI_RESOURCE_INDICATOR),
    );

    DynamicOAuthRequest {
        authorization_url,
        code_verifier: verifier_seed,
        code_challenge_s256: challenge,
        state,
        nonce,
        redirect_uri,
        ext_agent_host_id,
    }
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_oauth_request_contains_required_pkce_and_chatgpt_direct_scopes() {
        let req = build_chatgpt_dynamic_oauth_request(19841, Uuid::nil());
        assert!(
            req.authorization_url
                .contains("client_id=dynamic_agent_client")
        );
        assert!(req.authorization_url.contains("chatgpt.tokens.use.direct"));
        assert!(req.authorization_url.contains("offline_access"));
        assert!(req.authorization_url.contains("agent_name_hint=Slipstream"));
        assert!(req.authorization_url.contains("code_challenge_method=S256"));
        assert!(req.redirect_uri.starts_with("http://127.0.0.1:19841/"));
    }
}
