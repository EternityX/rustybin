use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use std::sync::Arc;

use super::{bad_request, db_error_response};
use crate::db::{CreatePasteData, Database, DeletePasteData, UpdatePasteData};
use crate::error::json_error;
use crate::security::is_valid_id;

const INVALID_ID: &str = "Invalid paste ID format";
const NOT_FOUND: &str = "Paste not found";

// Handler for creating a new paste
pub async fn create_paste(
    State(db): State<Arc<Database>>,
    Json(payload): Json<CreatePasteData>,
) -> impl IntoResponse {
    if payload.data.is_empty() {
        return bad_request("Data is required");
    }

    match db.create_paste(payload) {
        Ok(paste) => (StatusCode::CREATED, Json(paste)).into_response(),
        Err(err) => db_error_response(err, NOT_FOUND, "Failed to create paste"),
    }
}

// Handler for getting a paste by ID
pub async fn get_paste(State(db): State<Arc<Database>>, Path(id): Path<String>) -> impl IntoResponse {
    if !is_valid_id(&id) {
        return bad_request(INVALID_ID);
    }

    match db.get_paste(&id) {
        Ok(Some(paste)) => (StatusCode::OK, Json(paste)).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, Json(json_error(NOT_FOUND))).into_response(),
        Err(err) => db_error_response(err, NOT_FOUND, "Failed to load paste"),
    }
}

// Handler for updating a paste
pub async fn update_paste(
    State(db): State<Arc<Database>>,
    Path(id): Path<String>,
    Json(payload): Json<UpdatePasteData>,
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

    match db.update_paste(&id, payload) {
        Ok(paste) => (StatusCode::OK, Json(paste)).into_response(),
        Err(err) => db_error_response(err, NOT_FOUND, "Failed to update paste"),
    }
}

// Handler for deleting a paste
pub async fn delete_paste(
    State(db): State<Arc<Database>>,
    Path(id): Path<String>,
    Json(payload): Json<DeletePasteData>,
) -> impl IntoResponse {
    if !is_valid_id(&id) {
        return bad_request(INVALID_ID);
    }
    if payload.edit_key.is_empty() {
        return bad_request("Edit key is required");
    }

    match db.delete_paste_with_key(&id, payload) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => db_error_response(err, NOT_FOUND, "Failed to delete paste"),
    }
}
