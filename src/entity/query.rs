use sea_orm::sea_query::{Expr, ExprTrait, Query, SelectStatement};

use super::user;

pub(crate) fn active_user_ids() -> SelectStatement {
    Query::select()
        .column(user::Column::Id)
        .from(user::Entity)
        .and_where(Expr::col(user::Column::Status).eq("active"))
        .to_owned()
}
