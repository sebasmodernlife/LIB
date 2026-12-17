use clap::ValueEnum;
use serde_json::json;

use crate::error::LibError;
use crate::store::BranchRecord;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CredentialsFormat {
    Table,
    Uri,
    Env,
    Json,
}

pub fn short_id(id: &str) -> &str {
    if id.len() > 12 {
        &id[..12]
    } else {
        id
    }
}

pub fn format_credentials_block(branch: &BranchRecord, include_direct: bool) -> String {
    let mut out = String::new();
    out.push_str("============================================================\n");
    out.push_str(&format!("  LIB Environment Ready — Branch: {}\n", branch.name));
    out.push_str(&format!(
        "  Container: {} ({})\n",
        branch.container_name,
        short_id(&branch.container_id)
    ));
    out.push_str("============================================================\n");
    out.push_str("  [Recommended] Connection via LIB Proxy:\n");
    out.push_str(&format!("    Host     : {}\n", branch.proxy_host));
    out.push_str(&format!("    Port     : {}\n", branch.proxy_port));
    out.push_str(&format!("    Database : {}\n", branch.database));
    out.push_str(&format!("    User     : {}\n", branch.user));
    out.push_str(&format!("    Password : {}\n", branch.password));
    out.push_str(&format!("    URI      : {}\n", branch.proxy_uri()));

    if include_direct {
        out.push('\n');
        out.push_str("  [Debug Only] Direct Docker Container Connection:\n");
        out.push_str(&format!("    Host     : {}\n", branch.local_host));
        out.push_str(&format!("    Port     : {}\n", branch.local_port));
        out.push_str(&format!("    URI      : {}\n", branch.direct_uri()));
        out.push_str("    WARNING  : Bypassing the LIB proxy disables lazy hydration\n");
        out.push_str("               and query logging for `lib summary-doc`.\n");
    }

    out.push_str("============================================================");
    out
}

pub fn format_credentials(
    branch: &BranchRecord,
    format: CredentialsFormat,
    include_direct: bool,
) -> Result<String, LibError> {
    match format {
        CredentialsFormat::Table => Ok(format_credentials_block(branch, include_direct)),
        CredentialsFormat::Uri => {
            if include_direct {
                Ok(format!("{}\n{}", branch.proxy_uri(), branch.direct_uri()))
            } else {
                Ok(branch.proxy_uri())
            }
        }
        CredentialsFormat::Env => {
            let mut out = format!("DATABASE_URL={}", branch.proxy_uri());
            if include_direct {
                out.push_str(&format!("\nDIRECT_DATABASE_URL={}", branch.direct_uri()));
            }
            Ok(out)
        }
        CredentialsFormat::Json => {
            let mut obj = json!({
                "branch": branch.name,
                "is_active": branch.is_active,
                "container_name": branch.container_name,
                "container_id": branch.container_id,
                "proxy": {
                    "host": branch.proxy_host,
                    "port": branch.proxy_port,
                    "database": branch.database,
                    "user": branch.user,
                    "password": branch.password,
                    "uri": branch.proxy_uri(),
                }
            });
            if include_direct {
                obj["direct"] = json!({
                    "host": branch.local_host,
                    "port": branch.local_port,
                    "database": branch.database,
                    "user": branch.user,
                    "password": branch.password,
                    "uri": branch.direct_uri(),
                    "warning": "Bypassing the LIB proxy disables lazy hydration and query logging for lib summary-doc."
                });
            }
            serde_json::to_string_pretty(&obj)
                .map_err(|e| LibError::Store(format!("Failed to serialize credentials JSON: {e}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_branch() -> BranchRecord {
        BranchRecord {
            name: "main".to_string(),
            container_name: "lib-demo".to_string(),
            container_id: "0123456789abcdef".to_string(),
            runtime: "docker".to_string(),
            local_host: "127.0.0.1".to_string(),
            local_port: 5434,
            proxy_host: "127.0.0.1".to_string(),
            proxy_port: 5439,
            database: "app_local".to_string(),
            user: "lib_local".to_string(),
            password: "lib_password".to_string(),
            is_active: true,
        }
    }

    #[test]
    fn credentials_block_includes_proxy_and_direct_warning() {
        let branch = sample_branch();
        let text = format_credentials_block(&branch, true);
        assert!(text.contains("Branch: main"));
        assert!(text.contains("0123456789ab"));
        assert!(text.contains(&branch.proxy_uri()));
        assert!(text.contains(&branch.direct_uri()));
        assert!(text.contains("WARNING"));
    }

    #[test]
    fn credentials_formats_uri_env_and_json() {
        let branch = sample_branch();

        let uri = format_credentials(&branch, CredentialsFormat::Uri, false).unwrap();
        assert_eq!(uri, branch.proxy_uri());

        let env = format_credentials(&branch, CredentialsFormat::Env, true).unwrap();
        assert!(env.contains(&format!("DATABASE_URL={}", branch.proxy_uri())));
        assert!(env.contains(&format!("DIRECT_DATABASE_URL={}", branch.direct_uri())));

        let json_str = format_credentials(&branch, CredentialsFormat::Json, true).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["branch"], "main");
        assert_eq!(parsed["proxy"]["uri"], branch.proxy_uri());
        assert_eq!(parsed["direct"]["uri"], branch.direct_uri());
    }
}
