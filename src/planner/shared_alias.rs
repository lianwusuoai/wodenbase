//! Disambiguate a derived table and a catalog relation sharing a SQL alias.
//! Physical joins, predicate pushdown and materialized inputs require distinct
//! identities. Bind the original qualifiers before any of those passes run.

use super::*;
use crate::parser::visit::{self, AstVisitor, AstVisitorMut};

fn sources(s: &Select) -> impl Iterator<Item = (&TableRef, Option<&SubQuery>)> {
    s.from
        .first()
        .map(|t| (t, s.derived.as_ref()))
        .into_iter()
        .chain(s.joins.iter().map(|j| (&j.table, j.derived.as_ref())))
}

// A parenthesized join without its own alias publishes its leaves into
// the enclosing block, just like build_column_scope.
fn leaves<'a>(s: &'a Select, out: &mut Vec<(&'a TableRef, bool)>) {
    for (t, d) in sources(s) {
        if t.name == "$nested_join_preserve" {
            if let Some(inner) = d.and_then(SubQuery::leftmost_select) {
                leaves(inner, out);
                continue;
            }
        }
        out.push((t, d.is_some()));
    }
}

pub(crate) fn has_collision(s: &Select) -> bool {
    if s.joins.is_empty() {
        return false;
    }
    // Catalog identities are qualified by this point. Ordinary joins do
    // not need any allocation or additional schema lookups.
    if sources(s).all(|(t, d)| d.is_none() && t.name.contains('.')) {
        return false;
    }
    let mut refs = Vec::new();
    leaves(s, &mut refs);
    refs.iter().enumerate().any(|(index, (table, derived))| {
        (*derived
            || (!table.name.contains('.') && crate::engine::executor::cte::has_cte(&table.name)))
            && refs.iter().enumerate().any(|(other_index, (other, _))| {
                // Temporary table keys use a physical ID. The column
                // scope below knows the session-visible table name.
                other_index != index
                    && (other
                        .optimizer_hint_name()
                        .eq_ignore_ascii_case(table.optimizer_hint_name())
                        || (other.alias.is_none() && other.name.starts_with("__wb_temp.")))
            })
    })
}

// Include nested names and references, even invalid references. A generated
// identifier must never make a previously unknown qualifier resolvable.
#[derive(Default)]
struct Names(HashSet<String>);
impl AstVisitor for Names {
    fn enter_table_ref(&mut self, table: &TableRef) {
        self.0
            .insert(table.optimizer_hint_name().to_ascii_lowercase());
        self.0.insert(table.name.to_ascii_lowercase());
    }
    fn enter_select(&mut self, s: &Select) {
        for item in &s.projection {
            if let SelectItem::QualifiedWildcard(q) = item {
                self.0.insert(q.to_ascii_lowercase());
            }
        }
    }
    fn enter_expr(&mut self, expr: &Expr) {
        if let Expr::CompoundIdentifier(parts) | Expr::DefaultQualified(parts) = expr {
            if let [.., q, _] = parts.as_slice() {
                self.0.insert(q.to_ascii_lowercase());
            }
        }
    }
}

struct Bind<'a> {
    db: &'a Database,
    scope: &'a [ScopeTable],
    // The index into the original FROM list is also the ON visibility boundary.
    private: &'a [Option<String>],
    visible: Option<usize>,
    nested: Vec<Vec<ScopeTable>>,
    // Transparent join groups share the cursor of their enclosing block.
    group: bool,
    frames: Vec<bool>,
    using: &'a [Option<(JoinType, bool, Vec<String>)>],
    failure: Option<QueryError>,
}

impl AstVisitorMut for Bind<'_> {
    // The ordinary visitor does not install the lexical WITH registry.
    // Describe its definitions without reading rows, then bind correlated
    // references in exactly the same scope as column validation.
    fn enter_query(&mut self, query: &mut SubQuery) {
        let SubQuery::WithCte(with) = query else {
            return;
        };
        use crate::engine::executor::{cte, select};
        let stubs = cte::describe_definitions(&with.ctes, |body| {
            select::describe_subquery_columns(self.db, body)
        });
        match stubs {
            Ok(stubs) => cte::with_cte_registry_extended(stubs, || {
                for definition in &mut with.ctes {
                    visit::visit_query_mut(self, &mut definition.query);
                }
                visit::visit_query_mut(self, &mut with.body);
            }),
            Err(err) => self.failure = Some(err),
        }
    }
    fn walk_query_children(&self, query: &SubQuery) -> bool {
        !matches!(query, SubQuery::WithCte(_))
    }
    fn enter_select(&mut self, s: &mut Select) {
        let local = !self.frames.is_empty() && !std::mem::take(&mut self.group);
        self.frames.push(local);
        if local {
            match build_column_scope(self.db, s, None) {
                Ok(scope) => self.nested.push(scope.tables),
                Err(e) => {
                    self.failure = Some(e);
                    self.nested.push(Vec::new());
                }
            }
        }
    }
    fn exit_select(&mut self, _: &mut Select) {
        if self.frames.pop() == Some(true) {
            self.nested.pop();
        }
    }
    fn enter_table_ref(&mut self, table: &mut TableRef) {
        if !self.nested.is_empty() {
            return;
        }
        if table.name == "$nested_join_preserve" {
            self.group = true;
            return;
        }
        // The visitor sees the projection first, then each right source
        // before its ON condition. WHERE through ORDER BY see all inputs.
        let index = self.visible.unwrap_or(0);
        self.visible = Some(index + 1);
        if let Some(Some(key)) = self.private.get(index) {
            table.alias = Some(key.clone());
            if !crate::engine::executor::cte::has_cte(&table.name) {
                table.name.clone_from(key);
            }
        }
    }
    fn enter_expr(&mut self, expr: &mut Expr) {
        if self.failure.is_some() {
            return;
        }
        let (Expr::CompoundIdentifier(parts) | Expr::DefaultQualified(parts)) = expr else {
            return;
        };
        let [.., q, column] = parts.as_mut_slice() else {
            return;
        };
        let owns = |t: &ScopeTable| t.matches_name(q) && t.has_column(column);
        if self.nested.iter().flatten().any(owns) {
            return;
        }
        let mut owners = self
            .scope
            .iter()
            .take(self.visible.unwrap_or(self.scope.len()))
            .enumerate()
            .filter(|(_, t)| owns(t));
        let Some((mut i, _)) = owners.next() else {
            return;
        };
        if let Some((other, _)) = owners.next() {
            // A merged USING/NATURAL key is one unqualified output. For
            // a shared qualifier MySQL resolves the non-preserved input.
            match self.using.get(other).and_then(Option::as_ref) {
                Some((kind, natural, cols))
                    if *natural || cols.iter().any(|c| c.eq_ignore_ascii_case(column)) =>
                {
                    if *kind != JoinType::Right {
                        i = other;
                    }
                }
                _ => {
                    self.failure = Some(
                        crate::error::catalog::ER_NON_UNIQ_ERROR
                            .error(format!("Column '{q}.{column}' is ambiguous")),
                    );
                    return;
                }
            }
        }
        if let Some(private) = &self.private[i] {
            q.clone_from(private);
        }
    }
}

// MySQL expands q.* in the order of the normalized join tree. For a
// RIGHT JOIN its preserved side comes first. A bare * has different rules.
fn qualified_star_order(s: &Select, order: &mut Vec<usize>) {
    let start = order.len();
    for (i, (table, query)) in sources(s).enumerate() {
        let previous = order.len();
        if let Some(inner) = query
            .and_then(SubQuery::leftmost_select)
            .filter(|_| table.name == "$nested_join_preserve")
        {
            qualified_star_order(inner, order);
        } else {
            order.push(previous);
        }
        if i > 0 && s.joins[i - 1].join_type == JoinType::Right {
            order[start..].rotate_left(previous - start);
        }
    }
}

/// Published table aliases for direct output slots, in projection order.
pub(crate) fn bind(db: &Database, s: &mut Select) -> Result<Vec<(usize, String)>, QueryError> {
    if !has_collision(s) {
        return Ok(Vec::new());
    }
    let scope = build_column_scope(db, s, None)?;
    let mut names = Names::default();
    visit::visit_select(&mut names, s);
    let mut serial = 0;
    let mut refs = Vec::new();
    leaves(s, &mut refs);
    if refs.len() != scope.tables.len() {
        return Err(crate::error::catalog::ER_NOT_SUPPORTED_YET
            .error("Cannot resolve shared aliases in this join group"));
    }
    let private: Vec<_> = refs
        .iter()
        .map(|(t, d)| {
            let alias = t.optimizer_hint_name();
            if (!*d && !crate::engine::executor::cte::has_cte(&t.name))
                || scope.matching_tables(alias).count() < 2
            {
                return None;
            }
            loop {
                serial += 1;
                let key = format!("__wb_derived_{serial}");
                if names.0.insert(key.clone()) && !crate::engine::executor::cte::has_cte(&key) {
                    return Some(key);
                }
            }
        })
        .collect();
    if private.iter().all(Option::is_none) {
        return Ok(Vec::new());
    }
    let mut using = vec![None];
    using.extend(s.joins.iter().map(|j| {
        (j.natural || !j.using_columns.is_empty())
            .then(|| (j.join_type, j.natural, j.using_columns.clone()))
    }));
    let mut walker = Bind {
        db,
        scope: &scope.tables,
        private: &private,
        visible: None,
        nested: vec![],
        frames: vec![],
        group: false,
        using: &using,
        failure: None,
    };
    visit::visit_select_mut(&mut walker, s);
    if let Some(e) = walker.failure {
        return Err(e);
    }
    // A qualified star denotes every matching source, including duplicate
    // output names. Use the original scope to preserve source order.
    let mut projection = Vec::with_capacity(s.projection.len());
    let mut order = Vec::new();
    for item in std::mem::take(&mut s.projection) {
        if let SelectItem::QualifiedWildcard(q) = &item {
            if scope.matching_tables(q).count() > 1 {
                if order.is_empty() {
                    qualified_star_order(s, &mut order);
                }
                for &i in &order {
                    let table = &scope.tables[i];
                    if !table.matches_name(q) {
                        continue;
                    }
                    let qualifier = private[i].as_deref().unwrap_or(q);
                    projection.extend(table.wildcard_columns().iter().map(|col| {
                        SelectItem::Expr {
                            expr: Expr::CompoundIdentifier(vec![qualifier.to_owned(), col.clone()]),
                            alias: Some(col.clone()),
                        }
                    }));
                }
                continue;
            }
        }
        projection.push(item);
    }
    s.projection = projection;
    s.table = s.from.first().map(|t| t.name.clone());
    // Resolve bare coalesced keys before assigning output provenance.
    if select_has_join_using_natural(s) {
        resolve_join_using_natural(db, s)?;
    }
    if s.projection
        .iter()
        .any(|item| !matches!(item, SelectItem::Expr { .. }))
    {
        freeze_select_wildcards(db, s)?;
    }
    let mut published = vec![];
    for (index, item) in s.projection.iter().enumerate() {
        let SelectItem::Expr { expr, .. } = item else {
            continue;
        };
        // A scalar SELECT without a local FROM can pass through a direct
        // outer reference, including its original table metadata.
        let column = match expr {
            Expr::Subquery(sub) if sub.from.is_empty() => match sub.projection.as_slice() {
                [SelectItem::Expr { expr, .. }] => expr,
                _ => continue,
            },
            _ => expr,
        };
        let pos = match column {
            Expr::CompoundIdentifier(parts) => {
                let [.., q, _] = parts.as_slice() else {
                    continue;
                };
                private
                    .iter()
                    .position(|name| name.as_ref() == Some(q))
                    .or_else(|| {
                        scope
                            .tables
                            .iter()
                            .enumerate()
                            .position(|(i, t)| private[i].is_none() && t.matches_name(q))
                    })
            }
            Expr::Identifier(name) if scope.column_matches(None, name, true) == 1 => {
                scope.tables.iter().position(|t| t.has_column(name))
            }
            _ => None,
        };
        if let Some(pos) = pos {
            let table = &scope.tables[pos];
            let name = table.alias.as_ref().unwrap_or(&table.name);
            if scope.matching_tables(name).count() > 1 {
                published.push((index, name.clone()));
            }
        }
    }
    Ok(published)
}

pub(crate) fn publish(columns: &mut [crate::types::Column], aliases: &[(usize, String)]) {
    for (i, alias) in aliases {
        if let Some(c) = columns.get_mut(*i) {
            c.source.table.clone_from(alias);
        }
    }
}

// Unaliased parenthesized joins are materialized as SELECT * internally.
// Their consumers bind by the leaf alias, even for a computed column with
// no physical origin. Keep the real origin in org_table.
pub(crate) fn restore_join_leaves(
    db: &Database,
    sub: &SubQuery,
    columns: &mut [Column],
) -> Result<(), QueryError> {
    let Some(group) = sub.as_select() else {
        return Ok(());
    };
    if !matches!(group.projection.as_slice(), [SelectItem::Wildcard])
        || select_has_join_using_natural(group)
    {
        return Ok(());
    }
    let scope = build_column_scope(db, group, None)?;
    let mut outputs = columns.iter_mut();
    for table in scope.tables.iter().filter(|t| t.visible) {
        let alias = table.alias.as_ref().unwrap_or(&table.name);
        for column in outputs.by_ref().take(table.wildcard_columns().len()) {
            column.source.table.clone_from(alias);
        }
    }
    Ok(())
}
