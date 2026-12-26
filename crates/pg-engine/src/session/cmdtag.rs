//! `CreateCommandTag`: the command tag of a parsed statement, as the process title, a
//! non-volatile function's refusal and SPI's errors name it.

use std::borrow::Cow;

use pg_query::NodeEnum;
use pg_query::protobuf as pb;

use crate::error::{Error, code};

/// CreateCommandName of `n` ("???" for what isn't a statement).
pub(crate) fn command_tag(n: &NodeEnum) -> Cow<'static, str> {
    use NodeEnum as N;
    use pb::TransactionStmtKind as K;
    let reset = |k: i32| k == pb::VariableSetKind::VarReset as i32 || k == pb::VariableSetKind::VarResetAll as i32;
    Cow::Borrowed(match n {
        N::SelectStmt(s) if crate::sql::binder::ast::select_into(s).is_some() => "SELECT INTO",
        N::SelectStmt(_) => "SELECT",
        N::InsertStmt(_) => "INSERT",
        N::UpdateStmt(_) => "UPDATE",
        N::DeleteStmt(_) => "DELETE",
        N::MergeStmt(_) => "MERGE",
        N::DoStmt(_) => "DO",
        N::CallStmt(_) => "CALL",
        N::ExplainStmt(_) => "EXPLAIN",
        N::CopyStmt(_) => "COPY",
        N::VariableSetStmt(s) if reset(s.kind) => "RESET",
        N::VariableSetStmt(_) => "SET",
        N::VariableShowStmt(_) => "SHOW",
        N::PrepareStmt(_) => "PREPARE",
        N::ExecuteStmt(_) => "EXECUTE",
        N::DeallocateStmt(s) if s.name.is_empty() => "DEALLOCATE ALL",
        N::DeallocateStmt(_) => "DEALLOCATE",
        N::DeclareCursorStmt(_) => "DECLARE CURSOR",
        N::FetchStmt(f) if f.ismove => "MOVE",
        N::FetchStmt(_) => "FETCH",
        N::ClosePortalStmt(s) if s.portalname.is_empty() => "CLOSE CURSOR ALL",
        N::ClosePortalStmt(_) => "CLOSE CURSOR",
        N::ConstraintsSetStmt(_) => "SET CONSTRAINTS",
        N::LockStmt(_) => "LOCK TABLE",
        N::TruncateStmt(_) => "TRUNCATE TABLE",
        N::VacuumStmt(v) if !v.is_vacuumcmd => "ANALYZE",
        N::VacuumStmt(_) => "VACUUM",
        N::ClusterStmt(_) => "CLUSTER",
        N::ReindexStmt(_) => "REINDEX",
        N::CheckPointStmt(_) => "CHECKPOINT",
        N::ListenStmt(_) => "LISTEN",
        N::UnlistenStmt(_) => "UNLISTEN",
        N::NotifyStmt(_) => "NOTIFY",
        N::LoadStmt(_) => "LOAD",
        N::DiscardStmt(s) => match pb::DiscardMode::try_from(s.target) {
            Ok(pb::DiscardMode::DiscardPlans) => "DISCARD PLANS",
            Ok(pb::DiscardMode::DiscardTemp) => "DISCARD TEMP",
            Ok(pb::DiscardMode::DiscardSequences) => "DISCARD SEQUENCES",
            _ => "DISCARD ALL",
        },
        N::TransactionStmt(s) => match K::try_from(s.kind).unwrap_or(K::TransStmtBegin) {
            K::TransStmtBegin => "BEGIN",
            K::TransStmtStart => "START TRANSACTION",
            K::TransStmtCommit => "COMMIT",
            K::TransStmtRollback | K::TransStmtRollbackTo => "ROLLBACK",
            K::TransStmtSavepoint => "SAVEPOINT",
            K::TransStmtRelease => "RELEASE",
            K::TransStmtPrepare => "PREPARE TRANSACTION",
            K::TransStmtCommitPrepared => "COMMIT PREPARED",
            K::TransStmtRollbackPrepared => "ROLLBACK PREPARED",
            _ => "???",
        },
        N::SecLabelStmt(_) => "SECURITY LABEL",
        N::GrantRoleStmt(g) if g.is_grant => "GRANT ROLE",
        N::GrantRoleStmt(_) => "REVOKE ROLE",
        N::AlterRoleSetStmt(_) => "ALTER ROLE",
        N::CreatedbStmt(_) => "CREATE DATABASE",
        N::DropdbStmt(_) => "DROP DATABASE",
        N::AlterDatabaseStmt(_) | N::AlterDatabaseSetStmt(_) => "ALTER DATABASE",
        N::CreateTableSpaceStmt(_) => "CREATE TABLESPACE",
        N::DropTableSpaceStmt(_) => "DROP TABLESPACE",
        N::AlterTableSpaceOptionsStmt(_) => "ALTER TABLESPACE",
        N::AlterSystemStmt(_) => "ALTER SYSTEM",
        N::CreateEventTrigStmt(_) => "CREATE EVENT TRIGGER",
        N::AlterEventTrigStmt(_) => "ALTER EVENT TRIGGER",
        N::AlterOwnerStmt(s) => {
            let t = pb::ObjectType::try_from(s.object_type).unwrap_or(pb::ObjectType::ObjectTable);
            return Cow::Owned(format!("ALTER {}", super::ddl::object_type_word(t)));
        }
        n => {
            return super::ddl::event_trigger::event_tag(n)
                .or_else(|| super::ddl::write_command(n))
                .map_or(Cow::Borrowed("???"), Cow::Owned);
        }
    })
}

/// SPI's and fmgr_sql's refusal, in a non-volatile function, of a command that isn't read
/// only (`CommandIsReadOnly`: any but a SELECT without row marks or a writing WITH).
pub(crate) fn not_allowed(tag: &str) -> Error {
    Error::new(code::FEATURE_NOT_SUPPORTED, format!("{tag} is not allowed in a non-volatile function"))
}
