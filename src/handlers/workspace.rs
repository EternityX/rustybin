use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use std::sync::Arc;

use super::{bad_request, db_error_response};
use crate::db::Database;
use crate::error::json_error;
use crate::models::workspace::{
    CreateWorkspaceRequest, CreateWorkspaceResponse, DeleteWorkspaceRequest,
    UpdateWorkspaceRequest, WorkspaceResponse,
};
use crate::security::is_valid_id;

const INVALID_ID: &str = "Invalid workspace ID format";
const NOT_FOUND: &str = "Workspace not found";

// Handler for creating a new workspace
pub async fn create_workspace(
    State(db): State<Arc<Database>>,
    Json(payload): Json<CreateWorkspaceRequest>,
) -> impl IntoResponse {
    if payload.data.is_empty() {
        return bad_request("Data is required");
    }

    match db.create_workspace(payload.data, payload.burn_after_read, payload.expires_in_minutes) {
        Ok(paste) => {
            let response = CreateWorkspaceResponse {
                id: paste.id,
                edit_key: paste.edit_key.unwrap_or_default(),
                created_at: paste.created_at,
                burn_after_read: paste.burn_after_read,
                expires_at: paste.expires_at,
            };
            (StatusCode::CREATED, Json(response)).into_response()
        }
        Err(err) => db_error_response(err, NOT_FOUND, "Failed to create workspace"),
    }
}

// Handler for getting a workspace by ID
pub async fn get_workspace(
    State(db): State<Arc<Database>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if !is_valid_id(&id) {
        return bad_request(INVALID_ID);
    }

    match db.get_workspace(&id) {
        Ok(Some(paste)) => {
            let response = WorkspaceResponse {
                id: paste.id,
                data: paste.data,
                created_at: paste.created_at,
                encryption_version: paste.encryption_version,
                burn_after_read: paste.burn_after_read,
                expires_at: paste.expires_at,
            };
            (StatusCode::OK, Json(response)).into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, Json(json_error(NOT_FOUND))).into_response(),
        Err(err) => db_error_response(err, NOT_FOUND, "Failed to load workspace"),
    }
}

// Handler for updating a workspace
pub async fn update_workspace(
    State(db): State<Arc<Database>>,
    Path(id): Path<String>,
    Json(payload): Json<UpdateWorkspaceRequest>,
) -> impl IntoResponse {
    if !is_valid_id(&id) {
        return bad_request(INVALID_ID);
    }
    if payload.data.is_empty() {
        return bad_request("Data is required");
    }
    if payload.edit_key.is_empty() {
        return bad_request("Edit key is required");
    }

    match db.update_workspace(&id, payload.data, payload.edit_key) {
        Ok(paste) => {
            let response = WorkspaceResponse {
                id: paste.id,
                data: String::new(),
                created_at: paste.created_at,
                encryption_version: paste.encryption_version,
                burn_after_read: paste.burn_after_read,
                expires_at: paste.expires_at,
            };
            (StatusCode::OK, Json(response)).into_response()
        }
        Err(err) => db_error_response(err, NOT_FOUND, "Failed to update workspace"),
    }
}

// Handler for deleting a workspace
pub async fn delete_workspace(
    State(db): State<Arc<Database>>,
    Path(id): Path<String>,
    Json(payload): Json<DeleteWorkspaceRequest>,
) -> impl IntoResponse {
    if !is_valid_id(&id) {
        return bad_request(INVALID_ID);
    }
    if payload.edit_key.is_empty() {
        return bad_request("Edit key is required");
    }

    match db.delete_workspace_with_key(&id, &payload.edit_key) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => db_error_response(err, NOT_FOUND, "Failed to delete workspace"),
    }
}
