use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{
    parse_macro_input, punctuated::Punctuated, Data, DeriveInput, Expr, ExprLit, Fields,
    GenericArgument, Ident, Lit, Meta, PathArguments, Token, Type,
};

/// Derives `BatchCopyRow` for a named-field struct.
///
/// The table name defaults to the snake_case of the struct name.
/// Override it with `#[batch_copy(table = "my_table")]`.
///
/// Field types are mapped to PostgreSQL types automatically for common types.
/// For unknown types, annotate the field with `#[pg(TYPE)]`, e.g. `#[pg(TIMESTAMPTZ)]`.
#[proc_macro_derive(BatchCopy, attributes(batch_copy, pg))]
pub fn derive_batch_copy(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match derive_impl(input) {
        Ok(ts) => ts.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

fn derive_impl(input: DeriveInput) -> syn::Result<TokenStream2> {
    let name = &input.ident;

    let table_name = extract_table_name(&input)?;

    let fields = match &input.data {
        Data::Struct(s) => match &s.fields {
            Fields::Named(f) => &f.named,
            _ => {
                return Err(syn::Error::new_spanned(
                    name,
                    "BatchCopy requires a struct with named fields",
                ))
            }
        },
        _ => {
            return Err(syn::Error::new_spanned(
                name,
                "BatchCopy can only be derived for structs",
            ))
        }
    };

    let field_names: Vec<String> = fields
        .iter()
        .map(|f| {
            f.ident
                .as_ref()
                .expect("named struct fields always have an identifier")
                .to_string()
        })
        .collect();

    let columns = field_names.join(", ");
    let check_stmt = format!("SELECT {} FROM {} LIMIT 0", columns, table_name);
    let copy_stmt = format!(
        "COPY {} ({}) FROM STDIN (FORMAT binary)",
        table_name, columns
    );
    let copy_out_no_filter = format!(
        "COPY (SELECT {} FROM {}) TO STDOUT (FORMAT binary)",
        columns, table_name
    );
    let copy_out_with_filter = format!(
        "COPY (SELECT {} FROM {} WHERE {{}}) TO STDOUT (FORMAT binary)",
        columns, table_name
    );

    let pg_types: Vec<TokenStream2> = fields
        .iter()
        .map(field_pg_type)
        .collect::<syn::Result<_>>()?;

    let field_idents: Vec<&Ident> = fields
        .iter()
        .map(|f| {
            f.ident
                .as_ref()
                .expect("named struct fields always have an identifier")
        })
        .collect();

    let field_types: Vec<&Type> = fields.iter().map(|f| &f.ty).collect();

    let pushes = field_idents.iter().map(|id| {
        quote! { out.push(&self.#id as &(dyn ::batch_copy::__private::ToSql + Sync)); }
    });

    let from_row_fields = field_idents
        .iter()
        .zip(&field_types)
        .enumerate()
        .map(|(i, (id, ty))| {
            quote! { #id: row.try_get::<#ty>(#i)? }
        });

    let ddl_infos: Vec<(String, bool)> = fields
        .iter()
        .map(field_ddl_info)
        .collect::<syn::Result<_>>()?;

    let col_defs: Vec<String> = field_names
        .iter()
        .zip(&ddl_infos)
        .map(|(col, (ddl_type, nullable))| {
            if *nullable {
                format!("    {col} {ddl_type}")
            } else {
                format!("    {col} {ddl_type} NOT NULL")
            }
        })
        .collect();

    let ddl_stmt = format!(
        "CREATE TABLE {} (\n{}\n);",
        table_name,
        col_defs.join(",\n")
    );

    Ok(quote! {
        impl ::batch_copy::BatchCopyRow for #name {
            const CHECK_STATEMENT: &'static str = #check_stmt;
            const COPY_STATEMENT: &'static str = #copy_stmt;
            const DDL_STATEMENT: &'static str = #ddl_stmt;
            const TYPES: &'static [::batch_copy::__private::Type] = &[
                #(#pg_types),*
            ];
            fn fill_copy_refs<'a>(&'a self, out: &mut ::std::vec::Vec<&'a (dyn ::batch_copy::__private::ToSql + Sync)>) {
                #(#pushes)*
            }

            fn copy_out_statement(where_clause: ::std::option::Option<&str>) -> ::std::string::String {
                match where_clause {
                    ::std::option::Option::Some(clause) => ::std::format!(#copy_out_with_filter, clause),
                    ::std::option::Option::None => #copy_out_no_filter.to_string(),
                }
            }

            fn try_from_row(row: &::batch_copy::__private::BinaryCopyOutRow) -> ::std::result::Result<Self, ::batch_copy::__private::Error> {
                Ok(Self {
                    #(#from_row_fields),*
                })
            }
        }
    })
}

fn extract_table_name(input: &DeriveInput) -> syn::Result<String> {
    for attr in &input.attrs {
        if attr.path().is_ident("batch_copy") {
            let nested = attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?;
            for meta in nested {
                if let Meta::NameValue(nv) = meta {
                    if nv.path.is_ident("table") {
                        if let Expr::Lit(ExprLit {
                            lit: Lit::Str(s), ..
                        }) = nv.value
                        {
                            return Ok(s.value());
                        }
                    }
                }
            }
        }
    }
    Ok(to_snake_case(&input.ident.to_string()))
}

fn to_snake_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for (i, ch) in s.chars().enumerate() {
        if ch.is_uppercase() && i > 0 {
            out.push('_');
        }
        out.extend(ch.to_lowercase());
    }
    out
}

fn field_pg_type(field: &syn::Field) -> syn::Result<TokenStream2> {
    for attr in &field.attrs {
        if attr.path().is_ident("pg") {
            let variant = attr.parse_args::<Ident>()?;
            return Ok(quote! { ::batch_copy::__private::Type::#variant });
        }
    }

    infer_pg_type(&field.ty).ok_or_else(|| {
        syn::Error::new_spanned(
            &field.ty,
            "cannot infer PostgreSQL type for this field; annotate it with #[pg(TYPE)], \
             e.g. #[pg(TIMESTAMPTZ)], #[pg(JSONB)], #[pg(UUID)]",
        )
    })
}

fn is_option(ty: &Type) -> bool {
    if let Type::Path(tp) = ty {
        if let Some(last) = tp.path.segments.last() {
            return last.ident == "Option";
        }
    }
    false
}

fn field_ddl_info(field: &syn::Field) -> syn::Result<(String, bool)> {
    let nullable = is_option(&field.ty);
    for attr in &field.attrs {
        if attr.path().is_ident("pg") {
            let variant = attr.parse_args::<Ident>()?;
            return Ok((variant.to_string(), nullable));
        }
    }
    infer_ddl_type(&field.ty)
        .map(|t| (t, nullable))
        .ok_or_else(|| {
            syn::Error::new_spanned(
                &field.ty,
                "cannot infer PostgreSQL type for this field; annotate it with #[pg(TYPE)], \
                 e.g. #[pg(TIMESTAMPTZ)], #[pg(JSONB)], #[pg(UUID)]",
            )
        })
}

fn infer_ddl_type(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(tp) => {
            let last = tp.path.segments.last()?;
            let name = last.ident.to_string();

            if name == "Option" {
                if let PathArguments::AngleBracketed(ab) = &last.arguments {
                    if let Some(GenericArgument::Type(inner)) = ab.args.first() {
                        return infer_ddl_type(inner);
                    }
                }
                return None;
            }

            if name == "Vec" {
                if let PathArguments::AngleBracketed(ab) = &last.arguments {
                    if let Some(GenericArgument::Type(Type::Path(inner))) = ab.args.first() {
                        if inner.path.is_ident("u8") {
                            return Some("BYTEA".to_string());
                        }
                    }
                }
                return None;
            }

            Some(
                match name.as_str() {
                    "bool" => "BOOLEAN",
                    "i8" | "i16" => "SMALLINT",
                    "i32" => "INTEGER",
                    "i64" => "BIGINT",
                    "f32" => "REAL",
                    "f64" => "DOUBLE PRECISION",
                    "String" => "TEXT",
                    "NaiveDate" => "DATE",
                    "NaiveTime" => "TIME",
                    "NaiveDateTime" => "TIMESTAMP",
                    "DateTime" => "TIMESTAMPTZ",
                    "Uuid" => "UUID",
                    _ => return None,
                }
                .to_string(),
            )
        }
        Type::Reference(tr) => {
            if let Type::Path(inner) = tr.elem.as_ref() {
                if inner.path.is_ident("str") {
                    return Some("TEXT".to_string());
                }
            }
            None
        }
        _ => None,
    }
}

fn infer_pg_type(ty: &Type) -> Option<TokenStream2> {
    match ty {
        Type::Path(tp) => {
            let last = tp.path.segments.last()?;
            let name = last.ident.to_string();

            if name == "Option" {
                if let PathArguments::AngleBracketed(ab) = &last.arguments {
                    if let Some(GenericArgument::Type(inner)) = ab.args.first() {
                        return infer_pg_type(inner);
                    }
                }
                return None;
            }

            if name == "Vec" {
                if let PathArguments::AngleBracketed(ab) = &last.arguments {
                    if let Some(GenericArgument::Type(Type::Path(inner))) = ab.args.first() {
                        if inner.path.is_ident("u8") {
                            return Some(quote! { ::batch_copy::__private::Type::BYTEA });
                        }
                    }
                }
                return None;
            }

            Some(match name.as_str() {
                "bool" => quote! { ::batch_copy::__private::Type::BOOL },
                "i8" | "i16" => quote! { ::batch_copy::__private::Type::INT2 },
                "i32" => quote! { ::batch_copy::__private::Type::INT4 },
                "i64" => quote! { ::batch_copy::__private::Type::INT8 },
                "f32" => quote! { ::batch_copy::__private::Type::FLOAT4 },
                "f64" => quote! { ::batch_copy::__private::Type::FLOAT8 },
                "String" => quote! { ::batch_copy::__private::Type::TEXT },
                "NaiveDate" => quote! { ::batch_copy::__private::Type::DATE },
                "NaiveTime" => quote! { ::batch_copy::__private::Type::TIME },
                "NaiveDateTime" => quote! { ::batch_copy::__private::Type::TIMESTAMP },
                "DateTime" => quote! { ::batch_copy::__private::Type::TIMESTAMPTZ },
                "Uuid" => quote! { ::batch_copy::__private::Type::UUID },
                _ => return None,
            })
        }
        Type::Reference(tr) => {
            if let Type::Path(inner) = tr.elem.as_ref() {
                if inner.path.is_ident("str") {
                    return Some(quote! { ::batch_copy::__private::Type::TEXT });
                }
            }
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::parse_quote;

    fn inferred_type_name(ty: Type) -> String {
        let tokens = infer_pg_type(&ty)
            .expect("type should be inferable")
            .to_string();
        tokens
            .rsplit("::")
            .next()
            .expect("type token should have a final segment")
            .trim()
            .to_owned()
    }

    #[test]
    fn to_snake_case_matches_expected_table_names() {
        assert_eq!(to_snake_case("Order"), "order");
        assert_eq!(to_snake_case("OrderItem"), "order_item");
        assert_eq!(to_snake_case("order"), "order");
        assert_eq!(to_snake_case("HTTPServer"), "h_t_t_p_server");
        assert_eq!(to_snake_case("Order2Item"), "order2_item");
    }

    #[test]
    fn table_name_defaults_and_overrides() {
        let input: DeriveInput = parse_quote! {
            struct OrderItem {
                id: i64,
            }
        };
        assert_eq!(extract_table_name(&input).unwrap(), "order_item");

        let input: DeriveInput = parse_quote! {
            #[batch_copy(table = "custom_table")]
            struct OrderItem {
                id: i64,
            }
        };
        assert_eq!(extract_table_name(&input).unwrap(), "custom_table");

        let input: DeriveInput = parse_quote! {
            #[batch_copy(other = "ignored", table = "preferred")]
            struct OrderItem {
                id: i64,
            }
        };
        assert_eq!(extract_table_name(&input).unwrap(), "preferred");

        let input: DeriveInput = parse_quote! {
            #[batch_copy(other = "ignored")]
            struct OrderItem {
                id: i64,
            }
        };
        assert_eq!(extract_table_name(&input).unwrap(), "order_item");

        let input: DeriveInput = parse_quote! {
            #[batch_copy(table = 42)]
            struct OrderItem {
                id: i64,
            }
        };
        assert_eq!(extract_table_name(&input).unwrap(), "order_item");

        let input: DeriveInput = parse_quote! {
            #[other(table = "ignored")]
            struct OrderItem {
                id: i64,
            }
        };
        assert_eq!(extract_table_name(&input).unwrap(), "order_item");
    }

    #[test]
    fn pg_type_inference_covers_supported_types_and_wrappers() {
        assert_eq!(inferred_type_name(parse_quote!(bool)), "BOOL");
        assert_eq!(inferred_type_name(parse_quote!(i8)), "INT2");
        assert_eq!(inferred_type_name(parse_quote!(i16)), "INT2");
        assert_eq!(inferred_type_name(parse_quote!(i32)), "INT4");
        assert_eq!(inferred_type_name(parse_quote!(i64)), "INT8");
        assert_eq!(inferred_type_name(parse_quote!(f32)), "FLOAT4");
        assert_eq!(inferred_type_name(parse_quote!(f64)), "FLOAT8");
        assert_eq!(inferred_type_name(parse_quote!(String)), "TEXT");
        assert_eq!(inferred_type_name(parse_quote!(&str)), "TEXT");
        assert_eq!(inferred_type_name(parse_quote!(Vec<u8>)), "BYTEA");
        assert_eq!(inferred_type_name(parse_quote!(NaiveDate)), "DATE");
        assert_eq!(inferred_type_name(parse_quote!(NaiveTime)), "TIME");
        assert_eq!(inferred_type_name(parse_quote!(NaiveDateTime)), "TIMESTAMP");
        assert_eq!(
            inferred_type_name(parse_quote!(DateTime<Utc>)),
            "TIMESTAMPTZ"
        );
        assert_eq!(inferred_type_name(parse_quote!(Uuid)), "UUID");
        assert_eq!(inferred_type_name(parse_quote!(Option<i64>)), "INT8");
        assert_eq!(inferred_type_name(parse_quote!(Option<Vec<u8>>)), "BYTEA");

        assert!(infer_pg_type(&parse_quote!(Unknown)).is_none());
        assert!(infer_pg_type(&parse_quote!(Vec<u16>)).is_none());
        assert!(infer_pg_type(&parse_quote!(&String)).is_none());
        assert!(infer_pg_type(&parse_quote!(Option)).is_none());
        assert!(infer_pg_type(&parse_quote!((i32, i32))).is_none());
    }

    #[test]
    fn ddl_type_inference_covers_supported_types_and_wrappers() {
        let cases: Vec<(Type, &str)> = vec![
            (parse_quote!(bool), "BOOLEAN"),
            (parse_quote!(i8), "SMALLINT"),
            (parse_quote!(i16), "SMALLINT"),
            (parse_quote!(i32), "INTEGER"),
            (parse_quote!(i64), "BIGINT"),
            (parse_quote!(f32), "REAL"),
            (parse_quote!(f64), "DOUBLE PRECISION"),
            (parse_quote!(String), "TEXT"),
            (parse_quote!(&str), "TEXT"),
            (parse_quote!(Vec<u8>), "BYTEA"),
            (parse_quote!(NaiveDate), "DATE"),
            (parse_quote!(NaiveTime), "TIME"),
            (parse_quote!(NaiveDateTime), "TIMESTAMP"),
            (parse_quote!(DateTime<Utc>), "TIMESTAMPTZ"),
            (parse_quote!(Uuid), "UUID"),
            (parse_quote!(Option<String>), "TEXT"),
            (parse_quote!(Option<Vec<u8>>), "BYTEA"),
        ];
        for (ty, expected) in cases {
            assert_eq!(infer_ddl_type(&ty).as_deref(), Some(expected));
        }

        assert!(infer_ddl_type(&parse_quote!(Unknown)).is_none());
        assert!(infer_ddl_type(&parse_quote!(Vec<u16>)).is_none());
        assert!(infer_ddl_type(&parse_quote!(&String)).is_none());
        assert!(infer_ddl_type(&parse_quote!(Option)).is_none());
        assert!(infer_ddl_type(&parse_quote!((i32, i32))).is_none());
    }

    #[test]
    fn is_option_detects_only_option_paths() {
        assert!(is_option(&parse_quote!(Option<i64>)));
        assert!(is_option(&parse_quote!(std::option::Option<i64>)));
        assert!(!is_option(&parse_quote!(i64)));
        assert!(!is_option(&parse_quote!((i32, i32))));
    }

    #[test]
    fn field_attributes_override_inference() {
        let field: syn::Field = parse_quote! {
            #[pg(JSONB)]
            payload: serde_json::Value
        };
        assert!(field_pg_type(&field).unwrap().to_string().contains("JSONB"));
        let (ddl_type, nullable) = field_ddl_info(&field).unwrap();
        assert_eq!(ddl_type, "JSONB");
        assert!(!nullable);

        let field: syn::Field = parse_quote! {
            #[pg(JSONB)]
            payload: Option<serde_json::Value>
        };
        let (ddl_type, nullable) = field_ddl_info(&field).unwrap();
        assert_eq!(ddl_type, "JSONB");
        assert!(nullable);

        let field: syn::Field = parse_quote! {
            #[derive(Debug)]
            value: i64
        };
        assert!(field_pg_type(&field).unwrap().to_string().contains("INT8"));
        assert_eq!(
            field_ddl_info(&field).unwrap(),
            ("BIGINT".to_owned(), false)
        );

        let field: syn::Field = parse_quote! {
            note: Option<String>
        };
        assert!(field_pg_type(&field).unwrap().to_string().contains("TEXT"));
        assert_eq!(field_ddl_info(&field).unwrap(), ("TEXT".to_owned(), true));
    }

    #[test]
    fn unsupported_field_types_produce_helpful_errors() {
        let field: syn::Field = parse_quote! {
            payload: std::collections::HashMap<String, String>
        };
        let err = field_pg_type(&field).unwrap_err();
        assert!(err.to_string().contains("cannot infer PostgreSQL type"));
        assert!(err.to_string().contains("#[pg(TYPE)]"));
        assert!(field_ddl_info(&field).is_err());

        let field: syn::Field = parse_quote! {
            #[pg]
            value: i64
        };
        assert!(field_pg_type(&field).is_err());
        assert!(field_ddl_info(&field).is_err());
    }

    #[test]
    fn derive_impl_generates_statements_and_row_impl() {
        let input: DeriveInput = parse_quote! {
            #[batch_copy(table = "orders")]
            struct Order {
                id: i64,
                name: String,
                note: Option<String>,
                #[pg(JSONB)]
                payload: serde_json::Value,
            }
        };
        let tokens = derive_impl(input).unwrap().to_string();

        for expected in [
            "impl :: batch_copy :: BatchCopyRow for Order",
            "SELECT id, name, note, payload FROM orders LIMIT 0",
            "COPY orders (id, name, note, payload) FROM STDIN (FORMAT binary)",
            "COPY (SELECT id, name, note, payload FROM orders) TO STDOUT (FORMAT binary)",
            "COPY (SELECT id, name, note, payload FROM orders WHERE {}) TO STDOUT (FORMAT binary)",
            "CREATE TABLE orders (",
            "id BIGINT NOT NULL",
            "name TEXT NOT NULL",
            "note TEXT",
            "payload JSONB",
            "fn fill_copy_refs",
            "fn copy_out_statement",
            "fn try_from_row",
        ] {
            assert!(
                tokens.contains(expected),
                "generated tokens missing {expected:?}:\n{tokens}"
            );
        }
    }

    #[test]
    fn derive_impl_uses_default_table_name_and_attribute_overrides() {
        let input: DeriveInput = parse_quote! {
            struct OrderItem {
                id: i64,
                #[pg(INT8)]
                big: i64,
            }
        };
        let tokens = derive_impl(input).unwrap().to_string();
        assert!(tokens.contains("order_item"));
        assert!(tokens.contains("big INT8 NOT NULL"));

        let input: DeriveInput = parse_quote! {
            struct Empty {}
        };
        let tokens = derive_impl(input).unwrap().to_string();
        assert!(tokens.contains("CREATE TABLE empty"));
    }

    #[test]
    fn derive_impl_rejects_unsupported_inputs() {
        let input: DeriveInput = parse_quote! {
            enum NotAStruct {
                A,
            }
        };
        let err = derive_impl(input).unwrap_err();
        assert!(err.to_string().contains("can only be derived for structs"));

        let input: DeriveInput = parse_quote! {
            struct TupleStruct(i64, i64);
        };
        let err = derive_impl(input).unwrap_err();
        assert!(err
            .to_string()
            .contains("requires a struct with named fields"));

        let input: DeriveInput = parse_quote! {
            union UnionType {
                int_value: i64,
            }
        };
        let err = derive_impl(input).unwrap_err();
        assert!(err.to_string().contains("can only be derived for structs"));

        let input: DeriveInput = parse_quote! {
            struct BadField {
                payload: std::collections::HashMap<String, String>,
            }
        };
        let err = derive_impl(input).unwrap_err();
        assert!(err.to_string().contains("cannot infer PostgreSQL type"));
    }
}
