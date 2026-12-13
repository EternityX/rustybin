use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::IntoResponse,
};
use std::sync::Arc;

use crate::auth::AdminAuth;
use crate::db::Database;
use crate::error::json_error;
use crate::models::admin::{
    BulkDeleteRequest, BulkDeleteResponse, DeleteResponse, LoginRequest, PasteFilterParams,
    PasteListResponse, StatsQuery, StatsResponse, TimeSeriesPoint,
};
use crate::security::is_valid_id;

fn cookie_headers(cookie: &str) -> HeaderMap {
    let value = HeaderValue::from_str(cookie).expect("session cookie is visible ASCII");
    HeaderMap::from_iter([(header::SET_COOKIE, value)])
}

/// POST /v1/admin/login - authenticate with admin secret.
pub async fn admin_login(
    Extension(auth): Extension<Arc<AdminAuth>>,
    Json(body): Json<LoginRequest>,
) -> impl IntoResponse {
    if !auth.verify_secret(&body.secret) {
        tracing::warn!("Admin login failed: invalid secret");
        return (
            StatusCode::UNAUTHORIZED,
            HeaderMap::new(),
            Json(json_error("Invalid admin secret")),
        );
    }

    match auth.issue_token() {
        Ok((token, exp)) => {
            let expires_at = chrono::DateTime::from_timestamp(exp as i64, 0)
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_default();

            tracing::info!("Admin login successful");

            (
                StatusCode::OK,
                cookie_headers(&auth.session_cookie(&token)),
                Json(serde_json::json!({
                    "success": true,
                    "expires_at": expires_at
                })),
            )
        }
        Err(_) => {
            tracing::error!("Failed to generate admin token");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                HeaderMap::new(),
                Json(json_error("Failed to generate session token")),
            )
        }
    }
}

/// POST /v1/admin/logout - end every admin session and clear the cookie.
pub async fn admin_logout(Extension(auth): Extension<Arc<AdminAuth>>) -> impl IntoResponse {
    auth.revoke_all_sessions();
    tracing::info!("Admin logout");

    (
        StatusCode::OK,
        cookie_headers(&auth.expired_cookie()),
        Json(serde_json::json!({ "success": true })),
    )
}

/// GET /v1/admin/stats - retrieve dashboard statistics.
pub async fn admin_stats(
    State(db): State<Arc<Database>>,
    Query(query): Query<StatsQuery>,
) -> impl IntoResponse {
    let (start, end) = if query.range == "custom" {
        match (query.start, query.end) {
            (Some(s), Some(e)) => (Some(s), Some(e)),
            _ => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json_error(
                        "Custom range requires 'start' and 'end' parameters",
                    )),
                )
                    .into_response();
            }
        }
    } else {
        (None, None)
    };

    match db.get_dashboard_stats(&query.range, start, end) {
        Ok(stats) => {
            let response = StatsResponse {
                total_pastes: stats.total_pastes,
                pending_expiration: stats.pending_expiration,
                burn_after_read_count: stats.unread_pastes,
                total_size: stats.total_size,
                language_stats: stats.language_stats,
                pastes_over_time: stats
                    .pastes_over_time
                    .into_iter()
                    .map(|p| TimeSeriesPoint {
                        date: p.date,
                        count: p.count,
                    })
                    .collect(),
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!("Failed to fetch dashboard stats: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json_error("Failed to fetch statistics")),
            )
                .into_response()
        }
    }
}

/// GET /v1/admin/pastes - retrieve filtered, paginated paste list.
pub async fn admin_list_pastes(
    State(db): State<Arc<Database>>,
    Query(params): Query<PasteFilterParams>,
) -> impl IntoResponse {
    let page = params.page.max(1);
    let limit = params.limit.clamp(1, 100);
    let offset = (page - 1).saturating_mul(limit);

    match db.list_pastes_filtered(&params, limit, offset) {
        Ok((pastes, total)) => {
            let total_pages = if total == 0 {
                0
            } else {
                (total + limit - 1) / limit
            };

            let response = PasteListResponse {
                pastes,
                total,
                page,
                limit,
                total_pages,
            };

            (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!("Failed to list pastes: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json_error("Failed to fetch paste list")),
            )
                .into_response()
        }
    }
}

/// DELETE /v1/admin/pastes/:id - delete a single paste.
pub async fn admin_delete_paste(
    State(db): State<Arc<Database>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if !is_valid_id(&id) {
        return (StatusCode::BAD_REQUEST, Json(json_error("Invalid paste ID format")))
            .into_response();
    }

    match db.delete_paste_admin(&id) {
        Ok(()) => {
            tracing::info!("Admin deleted paste: {}", id);
            (
                StatusCode::OK,
                Json(
                    serde_json::to_value(DeleteResponse {
                        success: true,
                        deleted_id: id,
                    })
                    .unwrap(),
                ),
            )
                .into_response()
        }
        Err(crate::db::DbError::PasteNotFound) => {
            (StatusCode::NOT_FOUND, Json(json_error("Paste not found"))).into_response()
        }
        Err(e) => {
            tracing::error!("Failed to delete paste {}: {}", id, e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json_error("Failed to delete paste")),
            )
                .into_response()
        }
    }
}

/// DELETE /v1/admin/pastes - bulk delete multiple pastes.
pub async fn admin_bulk_delete(
    State(db): State<Arc<Database>>,
    Json(body): Json<BulkDeleteRequest>,
) -> impl IntoResponse {
    if body.ids.is_empty() || body.ids.len() > 100 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json_error(
                "Request must include between 1 and 100 paste IDs",
            )),
        )
            .into_response();
    }

    if !body.ids.iter().all(|id| is_valid_id(id)) {
        return (StatusCode::BAD_REQUEST, Json(json_error("Invalid paste ID format")))
            .into_response();
    }

    let id_list = body
        .ids
        .iter()
        .map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join(", ");

    match db.bulk_delete_pastes(&body.ids) {
        Ok((deleted_count, not_found)) => {
            tracing::info!(
                "Admin bulk deleted {} pastes (IDs: {})",
                deleted_count,
                id_list
            );

            let response = BulkDeleteResponse {
                success: true,
                deleted_count,
                not_found,
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!("Bulk delete failed: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json_error("Failed to delete pastes")),
            )
                .into_response()
        }
    }
}
