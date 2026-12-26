use super::S3Credentials;
use ring::hmac;
use sha2::{Digest, Sha256};

pub(crate) const EMPTY_PAYLOAD_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

const SERVICE: &str = "s3";
const ALGORITHM: &str = "AWS4-HMAC-SHA256";
const TERMINATOR: &str = "aws4_request";

pub(crate) struct SigningInput<'a> {
    pub method: &'a str,
    pub canonical_uri: &'a str,
    pub query_params: &'a [(String, String)],
    pub host: &'a str,
    pub region: &'a str,
    pub payload_sha256: &'a str,
    pub extra_headers: &'a [(&'a str, &'a str)],
    pub credentials: &'a S3Credentials,
    pub timestamp: time::OffsetDateTime,
}

pub(crate) struct SignedHeaders {
    pub authorization: String,
    pub amz_date: String,
    pub payload_sha256: String,
    pub security_token: Option<String>,
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

pub(crate) fn uri_encode(input: &str, encode_slash: bool) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~')
            || (!encode_slash && byte == b'/');
        if unreserved {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push(DIGITS[(byte >> 4) as usize] as char);
            encoded.push(DIGITS[(byte & 0x0f) as usize] as char);
        }
    }
    encoded
}

pub(crate) fn canonical_query_string(params: &[(String, String)]) -> String {
    let mut encoded: Vec<(String, String)> = params
        .iter()
        .map(|(key, value)| (uri_encode(key, true), uri_encode(value, true)))
        .collect();
    encoded.sort();
    let mut out = String::new();
    for (index, (key, value)) in encoded.iter().enumerate() {
        if index > 0 {
            out.push('&');
        }
        out.push_str(key);
        out.push('=');
        out.push_str(value);
    }
    out
}

pub(crate) fn format_amz_timestamps(timestamp: time::OffsetDateTime) -> (String, String) {
    let utc = timestamp.to_offset(time::UtcOffset::UTC);
    let date_stamp = format!(
        "{:04}{:02}{:02}",
        utc.year(),
        u8::from(utc.month()),
        utc.day()
    );
    let amz_date = format!(
        "{date_stamp}T{:02}{:02}{:02}Z",
        utc.hour(),
        utc.minute(),
        utc.second()
    );
    (amz_date, date_stamp)
}

fn normalize_header_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_space = false;
    for ch in value.trim().chars() {
        if ch == ' ' || ch == '\t' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let signing_key = hmac::Key::new(hmac::HMAC_SHA256, key);
    let tag = hmac::sign(&signing_key, data);
    tag.as_ref()
        .try_into()
        .expect("HMAC-SHA256 produces 32 bytes")
}

pub(crate) fn sign_request(input: SigningInput<'_>) -> SignedHeaders {
    let (amz_date, date_stamp) = format_amz_timestamps(input.timestamp);
    let mut headers: Vec<(String, String)> = Vec::with_capacity(4 + input.extra_headers.len());
    headers.push(("host".into(), normalize_header_value(input.host)));
    headers.push((
        "x-amz-content-sha256".into(),
        normalize_header_value(input.payload_sha256),
    ));
    headers.push(("x-amz-date".into(), amz_date.clone()));
    if let Some(token) = &input.credentials.session_token {
        headers.push(("x-amz-security-token".into(), normalize_header_value(token)));
    }
    for (name, value) in input.extra_headers {
        headers.push((name.to_ascii_lowercase(), normalize_header_value(value)));
    }
    headers.sort_by(|left, right| left.0.cmp(&right.0));

    let mut canonical_headers = String::new();
    let mut signed_headers = String::new();
    for (index, (name, value)) in headers.iter().enumerate() {
        canonical_headers.push_str(name);
        canonical_headers.push(':');
        canonical_headers.push_str(value);
        canonical_headers.push('\n');
        if index > 0 {
            signed_headers.push(';');
        }
        signed_headers.push_str(name);
    }

    let canonical_uri = if input.canonical_uri.is_empty() {
        "/"
    } else {
        input.canonical_uri
    };
    let canonical_query = canonical_query_string(input.query_params);
    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        input.method,
        canonical_uri,
        canonical_query,
        canonical_headers,
        signed_headers,
        input.payload_sha256
    );
    let credential_scope = format!("{date_stamp}/{}/{SERVICE}/{TERMINATOR}", input.region);
    let canonical_request_hash = sha256_hex(canonical_request.as_bytes());
    let string_to_sign =
        format!("{ALGORITHM}\n{amz_date}\n{credential_scope}\n{canonical_request_hash}");

    let mut secret_key = Vec::with_capacity(4 + input.credentials.secret_access_key.len());
    secret_key.extend_from_slice(b"AWS4");
    secret_key.extend_from_slice(input.credentials.secret_access_key.as_bytes());
    let k_date = hmac_sha256(&secret_key, date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, input.region.as_bytes());
    let k_service = hmac_sha256(&k_region, SERVICE.as_bytes());
    let k_signing = hmac_sha256(&k_service, TERMINATOR.as_bytes());
    let signature = hex_lower(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "{ALGORITHM} Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
        input.credentials.access_key_id
    );
    SignedHeaders {
        authorization,
        amz_date,
        payload_sha256: input.payload_sha256.to_owned(),
        security_token: input.credentials.session_token.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aws_test_credentials() -> S3Credentials {
        S3Credentials {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            session_token: None,
        }
    }

    fn aws_test_timestamp() -> time::OffsetDateTime {
        time::OffsetDateTime::from_unix_timestamp(1_369_353_600).unwrap()
    }

    #[test]
    fn matches_aws_s3_get_object_range_test_vector() {
        let signed = sign_request(SigningInput {
            method: "GET",
            canonical_uri: "/test.txt",
            query_params: &[],
            host: "examplebucket.s3.amazonaws.com",
            region: "us-east-1",
            payload_sha256: EMPTY_PAYLOAD_SHA256,
            extra_headers: &[("range", "bytes=0-9")],
            credentials: &aws_test_credentials(),
            timestamp: aws_test_timestamp(),
        });
        assert_eq!(signed.amz_date, "20130524T000000Z");
        assert_eq!(
            signed.authorization,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    #[test]
    fn matches_aws_s3_put_object_test_vector() {
        let payload_hash = sha256_hex(b"Welcome to Amazon S3.");
        assert_eq!(
            payload_hash,
            "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072"
        );
        let signed = sign_request(SigningInput {
            method: "PUT",
            canonical_uri: "/test%24file.text",
            query_params: &[],
            host: "examplebucket.s3.amazonaws.com",
            region: "us-east-1",
            payload_sha256: &payload_hash,
            extra_headers: &[
                ("date", "Fri, 24 May 2013 00:00:00 GMT"),
                ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
            ],
            credentials: &aws_test_credentials(),
            timestamp: aws_test_timestamp(),
        });
        assert_eq!(
            signed.authorization,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=date;host;x-amz-content-sha256;x-amz-date;x-amz-storage-class, Signature=98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
        );
    }

    #[test]
    fn matches_aws_s3_list_objects_query_sorting_and_encoding() {
        let signed = sign_request(SigningInput {
            method: "GET",
            canonical_uri: "/",
            query_params: &[
                ("max-keys".into(), "2".into()),
                ("prefix".into(), "J".into()),
            ],
            host: "examplebucket.s3.amazonaws.com",
            region: "us-east-1",
            payload_sha256: EMPTY_PAYLOAD_SHA256,
            extra_headers: &[],
            credentials: &aws_test_credentials(),
            timestamp: aws_test_timestamp(),
        });
        assert_eq!(
            signed.authorization,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
        );
        assert_eq!(
            canonical_query_string(&[
                ("prefix".into(), "session-files/a b".into()),
                ("list-type".into(), "2".into()),
            ]),
            "list-type=2&prefix=session-files%2Fa%20b"
        );
    }
}
