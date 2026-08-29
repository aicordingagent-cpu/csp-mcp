use csp_document_cli::{
    contract::{CliRequest, CliResponse, DEFAULT_MAX_OUTPUT_BYTES, MAX_REQUEST_BYTES},
    error::CspError,
    parser::{execute_request, response_within_output_limit, ClipfileAdapter},
};
use std::{
    io::{self, Read},
    process,
    sync::Arc,
};

fn main() {
    let (response, output_limit) = match read_request() {
        Ok(request) => {
            let output_limit = request.output_limit_or_default();
            (
                execute_request(request, Arc::new(ClipfileAdapter)),
                output_limit,
            )
        }
        Err(error) => (CliResponse::error(error), DEFAULT_MAX_OUTPUT_BYTES),
    };
    let response = response_within_output_limit(response, output_limit);
    let serialized = serde_json::to_string(&response).unwrap_or_else(|_| {
        "{\"schema_version\":\"1.0\",\"ok\":false,\"error\":{\"code\":\"SERIALIZATION_FAILED\",\"message\":\"The CLI could not serialize its response.\",\"retryable\":false}}".to_owned()
    });
    println!("{serialized}");

    if let CliResponse::Error(error) = &response {
        // 利用者パスや文書内容を stderr に出さない。
        eprintln!("csp-document-cli: {}", error.error.code);
        process::exit(1);
    }
}

fn read_request() -> Result<CliRequest, CspError> {
    let mut request_bytes = Vec::new();
    io::stdin()
        .lock()
        .take((MAX_REQUEST_BYTES + 1) as u64)
        .read_to_end(&mut request_bytes)
        .map_err(|_| CspError::invalid_request())?;
    if request_bytes.len() > MAX_REQUEST_BYTES {
        return Err(CspError::invalid_request());
    }
    serde_json::from_slice(&request_bytes).map_err(|_| CspError::invalid_request())
}
