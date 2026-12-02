use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, fs, io};

use mc_recipe_kb::{
    ArchiveRequest, DiagramCondition, DiagramLayout, DiagramPortContents, FindRequest,
    GAME_VERSION, GetRequest, ImportRequest, Recipe, RecipeDiagram, RecipeResult, RecipeStore,
    Retrieval, Scope, SearchRequest, Station, Status,
};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

fn test_path(variable: &str, fallback: impl FnOnce() -> PathBuf) -> PathBuf {
    env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or_else(fallback)
}

fn diagram(store: &RecipeStore, scope: Scope, id: &str) -> Option<RecipeDiagram> {
    store
        .get_recipe_diagram(&GetRequest {
            scope,
            id: id.into(),
        })
        .unwrap()
}

fn verify_crafting_diagrams(store: &RecipeStore) {
    let scope = Scope::new(GAME_VERSION);
    let furnace = diagram(store, scope.clone(), "minecraft:furnace").unwrap();
    let a = Some('A');
    let DiagramLayout::Available {
        width,
        height,
        grid,
        legend,
    } = &furnace.layout
    else {
        panic!("furnace must have a crafting grid");
    };
    assert_eq!((*width, *height), (3, 3));
    assert_eq!(*grid, [[a, a, a], [a, None, a], [a, a, a]]);
    let [entry] = legend.as_slice() else {
        panic!("expected one furnace symbol")
    };
    assert!(entry.choose_one);
    let [tag] = entry.alternatives.as_slice() else {
        panic!("expected a single tag")
    };
    assert_eq!(
        tag.tag.as_deref(),
        Some("minecraft:stone_crafting_materials")
    );
    let members: std::collections::BTreeSet<_> =
        tag.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        members,
        [
            "minecraft:blackstone",
            "minecraft:cobbled_deepslate",
            "minecraft:cobblestone"
        ]
        .into()
    );
    assert!(tag.items.iter().all(|item| item.name.is_some()));
    assert_eq!(furnace.result_name.as_deref(), Some("熔炉"));
    assert_eq!(
        furnace.result,
        RecipeResult::Fixed {
            item: "minecraft:furnace".into(),
            count: 1
        }
    );
    assert_eq!(
        format!(
            "{:x}",
            Sha256::digest(store.source_bytes(&furnace.evidence).unwrap())
        ),
        furnace.evidence.sha256
    );

    let piston = diagram(store, scope.clone(), "minecraft:piston").unwrap();
    let DiagramLayout::Available { grid, legend, .. } = piston.layout else {
        panic!("piston must have a crafting grid");
    };
    assert_eq!(
        grid,
        [
            [a, a, a],
            [Some('B'), Some('C'), Some('B')],
            [Some('B'), Some('D'), Some('B')]
        ]
    );
    assert_eq!(legend.len(), 4);
    assert_eq!(
        legend[0].alternatives[0].tag.as_deref(),
        Some("minecraft:planks")
    );
    for (entry, id) in legend[1..].iter().zip([
        "minecraft:cobblestone",
        "minecraft:iron_ingot",
        "minecraft:redstone",
    ]) {
        assert_eq!(entry.alternatives[0].item.as_deref(), Some(id));
        assert!(!entry.choose_one);
    }

    let torch = diagram(store, scope.clone(), "minecraft:torch").unwrap();
    let DiagramLayout::Available {
        width,
        height,
        grid,
        legend,
    } = torch.layout
    else {
        panic!("torch must have a crafting grid");
    };
    assert_eq!((width, height), (1, 2));
    assert_eq!(grid, [[a, None, None], [Some('B'), None, None], [None; 3]]);
    assert!(legend[0].choose_one);
    assert_eq!(
        legend[0]
            .alternatives
            .iter()
            .map(|option| option.item.as_deref().unwrap())
            .collect::<Vec<_>>(),
        ["minecraft:coal", "minecraft:charcoal"]
    );
    assert_eq!(
        legend[1].alternatives[0].item.as_deref(),
        Some("minecraft:stick")
    );
    assert_eq!(
        torch.result,
        RecipeResult::Fixed {
            item: "minecraft:torch".into(),
            count: 4
        }
    );

    assert!(diagram(store, scope.clone(), "minecraft:bundle").is_none());
    let bundle = Scope {
        bundle: true,
        ..scope
    };
    assert!(matches!(
        diagram(store, bundle, "minecraft:bundle").unwrap().layout,
        DiagramLayout::Available { .. }
    ));
}

fn verify_process_diagrams(store: &RecipeStore) {
    let scope = Scope::new(GAME_VERSION);
    for (id, context, input, output, count, ticks, xp) in [
        (
            "charcoal",
            "furnace",
            "#logs_that_burn",
            "charcoal",
            1,
            Some(200),
            Some(0.15),
        ),
        (
            "cooked_cod_from_campfire_cooking",
            "campfire",
            "cod",
            "cooked_cod",
            1,
            Some(600),
            Some(0.35),
        ),
        (
            "cooked_cod_from_smoking",
            "smoker",
            "cod",
            "cooked_cod",
            1,
            Some(100),
            Some(0.35),
        ),
        (
            "iron_ingot_from_blasting_raw_iron",
            "blast_furnace",
            "raw_iron",
            "iron_ingot",
            1,
            Some(100),
            Some(0.7),
        ),
        (
            "cut_copper_slab_from_cut_copper_stonecutting",
            "stonecutter",
            "cut_copper",
            "cut_copper_slab",
            2,
            None,
            None,
        ),
    ] {
        let diagram = diagram(store, scope.clone(), &format!("minecraft:{id}")).unwrap();
        let DiagramLayout::Process { process } = &diagram.layout else {
            panic!("{id} should have a process diagram");
        };
        assert_eq!(process.context.id, format!("minecraft:{context}"));
        assert_eq!(process.duration_ticks, ticks);
        assert_eq!(process.experience, xp);
        assert_eq!(process.inputs[0].amount.as_ref().unwrap().value, 1);
        assert_eq!(process.outputs[0].amount.as_ref().unwrap().value, count);
        let DiagramPortContents::Items {
            alternatives: inputs,
        } = &process.inputs[0].contents
        else {
            panic!("{id} should have item input");
        };
        if let Some(tag) = input.strip_prefix('#') {
            assert_eq!(
                inputs[0].tag.as_deref(),
                Some(format!("minecraft:{tag}").as_str())
            );
            assert!(
                inputs[0]
                    .items
                    .iter()
                    .any(|item| item.id == "minecraft:oak_log")
            );
            assert!(!inputs[0].evidence.is_empty());
        } else {
            assert_eq!(
                inputs[0].item.as_deref(),
                Some(format!("minecraft:{input}").as_str())
            );
        }
        let DiagramPortContents::Items {
            alternatives: outputs,
        } = &process.outputs[0].contents
        else {
            panic!("{id} should have item output");
        };
        assert_eq!(
            outputs[0].item.as_deref(),
            Some(format!("minecraft:{output}").as_str())
        );
        let png = mc_recipe_kb::render_diagram_png(&diagram).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    let vanilla = diagram(store, scope.clone(), "minecraft:charcoal").unwrap();
    let DiagramLayout::Process { mut process } = vanilla.layout else {
        panic!("charcoal should have a process diagram");
    };
    process.context.id = "test:world".into();
    process.context.name = "测试环境".into();
    process.conditions.push(DiagramCondition {
        id: "test:near_water".into(),
        description: "邻近水方块".into(),
    });
    let request = GetRequest {
        scope: scope.clone(),
        id: "minecraft:charcoal".into(),
    };
    let custom = store
        .get_recipe_diagram_with_layout(&request, |effective_scope, recipe| {
            assert_eq!(effective_scope, &scope);
            assert_eq!(recipe.serializer, "minecraft:smelting");
            assert!(recipe.definition.is_some());
            Ok(Some(DiagramLayout::Process { process }))
        })
        .unwrap()
        .unwrap();
    let json = serde_json::to_value(&custom).unwrap();
    assert_eq!(json["process"]["context"]["id"], "test:world");
    assert_eq!(json["process"]["conditions"][0]["id"], "test:near_water");
    assert_eq!(custom.evidence, vanilla.evidence);
}

fn corpus_inputs() -> ImportRequest {
    let project = Path::new(env!("CARGO_MANIFEST_DIR"));
    let baseline = project.join("var/sources/baseline");
    ImportRequest {
        source: test_path("MC_RECIPE_TEST_SOURCE", || baseline.clone()),
        client_jar: test_path("MC_RECIPE_TEST_CLIENT_JAR", || baseline.join("client.jar")),
        zh_cn: test_path("MC_RECIPE_TEST_ZH_CN", || baseline.join("zh_cn.json")),
    }
}

fn search(store: &RecipeStore, text: &str, scope: Scope) -> Retrieval {
    store
        .search(&SearchRequest {
            scope,
            text: text.into(),
            top_k: 50,
        })
        .unwrap()
}

fn get(store: &RecipeStore, id: &str, scope: Scope) -> Retrieval {
    store
        .get_recipe(&GetRequest {
            scope,
            id: id.into(),
        })
        .unwrap()
}

fn find(
    store: &RecipeStore,
    output: &str,
    ingredient: Option<&str>,
    station: Option<Station>,
) -> Retrieval {
    store
        .find_recipes(&FindRequest {
            scope: Scope::new(GAME_VERSION),
            output: Some(output.into()),
            ingredient: ingredient.map(str::to_owned),
            station,
        })
        .unwrap()
}

fn fixed_count(recipe: &Recipe, expected: &str) -> u32 {
    let RecipeResult::Fixed { item, count } = &recipe.result else {
        panic!("expected a fixed output for {}", recipe.id);
    };
    assert_eq!(item, expected);
    *count
}

fn check_copper(store: &RecipeStore) {
    let all = search(store, "切制铜台阶", Scope::new(GAME_VERSION));
    assert_eq!(all.schema_version, 1);
    assert_eq!(all.status, Status::Matches);
    assert_eq!(all.total_matches, 3);
    assert_eq!(all.recipes.len(), 3);
    let actual = all
        .recipes
        .iter()
        .map(|recipe| {
            (
                recipe.id.as_str(),
                fixed_count(recipe, "minecraft:cut_copper_slab"),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(
        actual,
        [
            ("minecraft:cut_copper_slab", 6),
            (
                "minecraft:cut_copper_slab_from_copper_block_stonecutting",
                8
            ),
            ("minecraft:cut_copper_slab_from_cut_copper_stonecutting", 2),
        ]
        .into_iter()
        .collect()
    );
    let stonecutting = search(store, "切制铜台阶 切石机", Scope::new(GAME_VERSION));
    assert_eq!(stonecutting.total_matches, 2);
    assert!(
        stonecutting
            .recipes
            .iter()
            .all(|recipe| recipe.station == Station::Stonecutting)
    );
    let only = find(
        store,
        "切制铜台阶",
        Some("切制铜"),
        Some(Station::Stonecutting),
    );
    let [only] = only.recipes.as_slice() else {
        panic!("expected exactly one cut copper stonecutting recipe");
    };
    assert_eq!(
        only.id,
        "minecraft:cut_copper_slab_from_cut_copper_stonecutting"
    );
    assert_eq!(fixed_count(only, "minecraft:cut_copper_slab"), 2);
    let phrased = search(
        store,
        "用切制铜在切石机做切制铜台阶",
        Scope::new(GAME_VERSION),
    );
    assert_eq!(phrased.total_matches, 1);
    assert_eq!(phrased.recipes[0].id, only.id);
    assert_eq!(
        search(store, "Cut Copper Slab", Scope::new(GAME_VERSION)).total_matches,
        3
    );
    let by_id = search(store, "minecraft:cut_copper_slab", Scope::new(GAME_VERSION));
    assert_eq!(by_id.total_matches, 1);
    assert_eq!(by_id.recipes[0].id, "minecraft:cut_copper_slab");
    let by_item = search(store, "minecraft:netherite_boots", Scope::new(GAME_VERSION));
    assert_eq!(by_item.total_matches, 1);
    assert_eq!(by_item.recipes[0].id, "minecraft:netherite_boots_smithing");
    let ambiguous = search(store, "Banner Pattern", Scope::new(GAME_VERSION));
    assert_eq!(ambiguous.status, Status::Ambiguous);
    assert_eq!(ambiguous.candidates[0].item_ids.len(), 4);
}

fn check_recipe_details(store: &RecipeStore, source: &Path) {
    let use_planks = search(store, "橡木木板能做什么", Scope::new(GAME_VERSION));
    assert_eq!(
        use_planks.filters.ingredient.as_deref(),
        Some("minecraft:oak_planks")
    );
    let recipe = use_planks
        .recipes
        .iter()
        .find(|recipe| recipe.id == "minecraft:crafting_table")
        .expect("oak planks should match the planks tag");
    let key = &recipe.ingredients[0];
    assert_eq!(key.count, 4);
    assert_eq!(
        recipe.pattern.as_deref(),
        Some(&["##".to_owned(), "##".to_owned()][..])
    );
    let tag = &key.alternatives[0];
    assert_eq!(tag.tag.as_deref(), Some("minecraft:planks"));
    assert!(tag.items.iter().any(|item| item == "minecraft:oak_planks"));
    assert!(
        tag.evidence
            .iter()
            .any(|evidence| evidence.path == "data/minecraft/tags/items/planks.json")
    );
    let charcoal = find(store, "minecraft:charcoal", Some("minecraft:oak_log"), None);
    assert_eq!(charcoal.total_matches, 1);
    let charcoal = &charcoal.recipes[0];
    assert_eq!(charcoal.cooking_ticks, Some(200));
    let nested_tag = &charcoal.ingredients[0].alternatives[0];
    assert_eq!(nested_tag.tag.as_deref(), Some("minecraft:logs_that_burn"));
    assert!(
        nested_tag
            .evidence
            .iter()
            .any(|evidence| evidence.path == "data/minecraft/tags/items/oak_logs.json")
    );

    let evidence = &recipe.evidence;
    assert_eq!(evidence.edition, "java");
    assert_eq!(evidence.version, "1.20.1");
    assert_eq!(
        evidence.source_commit,
        "2dedcb96cc58788e8b0206c93ae5e61faea2ed19"
    );
    assert_eq!(evidence.path, "data/minecraft/recipes/crafting_table.json");
    let raw = store.source_bytes(evidence).unwrap();
    assert_eq!(raw, fs::read(source.join(&evidence.path)).unwrap());
    assert_eq!(evidence.sha256, format!("{:x}", Sha256::digest(&raw)));

    let bed = get(store, "minecraft:dye_black_bed", Scope::new(GAME_VERSION));
    assert_eq!(bed.recipes[0].ingredients.len(), 2);
    assert_eq!(bed.recipes[0].ingredients[0].count, 1);
    assert_eq!(bed.recipes[0].ingredients[1].count, 1);
    assert_eq!(bed.recipes[0].ingredients[1].alternatives.len(), 15);

    let disabled = search(store, "收纳袋", Scope::new(GAME_VERSION));
    assert_eq!(disabled.status, Status::NotFound);
    let enabled = search(
        store,
        "收纳袋",
        Scope {
            bundle: true,
            ..Scope::new(GAME_VERSION)
        },
    );
    let [bundle] = enabled.recipes.as_slice() else {
        panic!("expected a single experimental bundle recipe");
    };
    assert_eq!(bundle.id, "minecraft:bundle");
    assert_eq!(bundle.feature.as_deref(), Some("minecraft:bundle"));
    assert_eq!(fixed_count(bundle, "minecraft:bundle"), 1);

    let fireworks = search(store, "烟花火箭", Scope::new(GAME_VERSION));
    let rocket = fireworks
        .recipes
        .iter()
        .find(|recipe| recipe.id == "minecraft:firework_rocket")
        .expect("firework rocket should be discoverable by its item name");
    assert_eq!(rocket.result, RecipeResult::CodeDefined);
    let trim = get(
        store,
        "minecraft:coast_armor_trim_smithing_template_smithing_trim",
        Scope::new(GAME_VERSION),
    );
    assert_eq!(trim.recipes[0].result, RecipeResult::CodeDefined);
    assert_eq!(trim.recipes[0].ingredients.len(), 3);
    let trims = search(store, "盔甲纹饰", Scope::new(GAME_VERSION));
    assert!(
        trims
            .recipes
            .iter()
            .any(|recipe| recipe.serializer == "minecraft:smithing_trim"
                && recipe.result == RecipeResult::CodeDefined)
    );
}

struct ScratchDirectory(PathBuf);

impl ScratchDirectory {
    fn create() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("mc-recipe-kb-{}-{nonce}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for ScratchDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_data(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let destination = to.join(entry.file_name());
        if kind.is_dir() {
            copy_data(&entry.path(), &destination)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), destination)?;
        } else {
            return Err(io::Error::other("unexpected non-file corpus entry"));
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires the verified Minecraft 1.20.1 corpus and language assets"]
fn verified_java_1_20_1_corpus() {
    let request = corpus_inputs();
    assert!(
        request.source.is_dir(),
        "missing corpus at {}",
        request.source.display()
    );
    assert!(
        request.client_jar.is_file(),
        "missing client JAR at {}",
        request.client_jar.display()
    );
    assert!(
        request.zh_cn.is_file(),
        "missing Chinese aliases at {}",
        request.zh_cn.display()
    );

    let mut store = RecipeStore::open(Path::new(":memory:")).unwrap();
    let report = store.import_snapshot(&request).unwrap();
    assert_eq!(report.version, "1.20.1");
    assert_eq!(report.recipes, 1175);
    assert_eq!(report.default_recipes, 1174);
    assert_eq!(report.experimental_recipes, 1);
    assert_eq!(report.source_files, 1199);
    assert!(!report.already_imported);
    verify_crafting_diagrams(&store);
    verify_process_diagrams(&store);
    let repeated = store.import_snapshot(&request).unwrap();
    assert!(repeated.already_imported);
    assert_eq!(repeated.digest, report.digest);
    assert_eq!(repeated.recipes, report.recipes);

    check_copper(&store);
    check_recipe_details(&store, &request.source);
    assert!(
        store
            .get_recipe(&GetRequest {
                scope: Scope::new("1.21.1"),
                id: "minecraft:crafting_table".into(),
            })
            .is_err()
    );

    let scratch = ScratchDirectory::create();
    copy_data(&request.source.join("data"), &scratch.0.join("data")).unwrap();
    let relative_recipe =
        "data/minecraft/recipes/cut_copper_slab_from_cut_copper_stonecutting.json";
    fs::write(scratch.0.join(relative_recipe), b"{broken-json").unwrap();
    let invalid = ImportRequest {
        source: scratch.0.clone(),
        ..request.clone()
    };

    let failure = store.import_snapshot(&invalid).unwrap_err();
    assert!(
        failure.to_string().contains(relative_recipe),
        "import should fail at the changed file: {failure}"
    );
    check_copper(&store);
    assert_eq!(
        store.import_snapshot(&request).unwrap().digest,
        report.digest
    );

    let mut empty = RecipeStore::open(Path::new(":memory:")).unwrap();
    assert!(empty.import_snapshot(&invalid).is_err());
    let repaired = empty.import_snapshot(&request).unwrap();
    assert!(!repaired.already_imported);
    assert_eq!(repaired.recipes, 1175);
    assert_eq!(repaired.digest, report.digest);
    check_copper(&empty);
}

#[derive(Deserialize)]
struct ArchiveCatalog {
    versions: Vec<ArchiveVersion>,
}

#[derive(Deserialize)]
struct ArchiveVersion {
    version: String,
    commit: String,
    default_recipes: usize,
}

#[test]
#[ignore = "requires the verified baseline, multi-version recipe archive and source Git cache"]
fn verified_java_version_archive() {
    let baseline = corpus_inputs();
    let project = Path::new(env!("CARGO_MANIFEST_DIR"));
    let archive = ArchiveRequest {
        archive: test_path("MC_RECIPE_TEST_ARCHIVE", || {
            project.join("var/sources/recipe-archive")
        }),
        source_git: test_path("MC_RECIPE_TEST_SOURCE_GIT", || {
            project.join("var/mcmeta-recipes/source.git")
        }),
    };
    let catalog: ArchiveCatalog = serde_json::from_slice(
        &fs::read(archive.archive.join("versions.json")).expect("read archive catalog"),
    )
    .expect("decode archive catalog");
    assert_eq!(catalog.versions.len(), 48);

    let mut store = RecipeStore::open(Path::new(":memory:")).unwrap();
    store.import_snapshot(&baseline).unwrap();
    let report = store.import_archive(&archive).unwrap();
    assert_eq!(report.baseline, GAME_VERSION);
    assert_eq!(report.versions, 48);
    assert!(!report.already_imported);

    let inherited = diagram(&store, Scope::new("1.20.2"), "minecraft:furnace").unwrap();
    assert_eq!(inherited.scope.version, "1.20.2");
    assert_eq!(inherited.evidence.version, GAME_VERSION);
    for (version, has_cherry) in [("1.19.4", false), ("1.20.2", true)] {
        let piston = diagram(&store, Scope::new(version), "minecraft:piston").unwrap();
        let DiagramLayout::Available { legend, .. } = piston.layout else {
            panic!("piston must have a crafting grid");
        };
        let tag = &legend[0].alternatives[0];
        assert_eq!(tag.tag.as_deref(), Some("minecraft:planks"));
        assert_eq!(
            tag.items
                .iter()
                .any(|item| item.id == "minecraft:cherry_planks"),
            has_cherry
        );
        assert!(
            tag.evidence
                .iter()
                .any(|evidence| evidence.version == version)
        );
    }

    for version in &catalog.versions {
        let scope = Scope::new(version.version.as_str());
        let retrieved = store
            .find_recipes(&FindRequest {
                scope: scope.clone(),
                output: None,
                ingredient: None,
                station: None,
            })
            .unwrap_or_else(|error| panic!("reconstruct Java {}: {error}", version.version));
        assert_eq!(retrieved.scope, scope);
        assert_eq!(
            retrieved.recipes.len(),
            version.default_recipes,
            "{}",
            version.version
        );
        assert_eq!(
            retrieved.total_matches, version.default_recipes,
            "{}",
            version.version
        );
        assert!(
            retrieved.recipes.iter().all(|r| r.feature.is_none()),
            "{}",
            version.version
        );
    }

    let source_commit = |version: &str| {
        catalog
            .versions
            .iter()
            .find(|entry| entry.version == version)
            .unwrap()
            .commit
            .as_str()
    };
    for (id, baseline_group, changed_group) in [
        (
            "minecraft:bamboo_fence",
            "wooden_custom_fence",
            "wooden_fence",
        ),
        (
            "minecraft:bamboo_fence_gate",
            "wooden_custom_fence_gate",
            "wooden_fence_gate",
        ),
    ] {
        for (requested, source_version, group, source_dir) in [
            (
                "1.20",
                GAME_VERSION,
                baseline_group,
                baseline.source.clone(),
            ),
            (
                "1.20.2",
                "1.20.2",
                changed_group,
                archive.archive.join("versions/1.20.2"),
            ),
        ] {
            let retrieved = get(&store, id, Scope::new(requested));
            assert_eq!(retrieved.scope.version, requested);
            let [recipe] = retrieved.recipes.as_slice() else {
                panic!("expected one {id} recipe for Java {requested}");
            };
            assert_eq!(recipe.group.as_deref(), Some(group));
            let evidence = &recipe.evidence;
            assert_eq!(evidence.version, source_version);
            assert_eq!(evidence.source_commit, source_commit(source_version));
            let raw = store.source_bytes(evidence).unwrap();
            assert_eq!(raw, fs::read(source_dir.join(&evidence.path)).unwrap());
            assert_eq!(evidence.sha256, format!("{:x}", Sha256::digest(&raw)));
        }
    }
    let search_result = search(&store, "竹栅栏", Scope::new("1.20.2"));
    assert!(search_result.recipes.iter().any(|recipe| {
        recipe.id == "minecraft:bamboo_fence" && recipe.group.as_deref() == Some("wooden_fence")
    }));

    let old_scope = Scope::new("1.19.4");
    let old = get(
        &store,
        "minecraft:netherite_sword_smithing",
        old_scope.clone(),
    );
    assert_eq!(old.recipes.len(), 1);
    assert_eq!(old.recipes[0].serializer, "minecraft:smithing");
    assert!(old.recipes[0].feature.is_none());
    assert_eq!(
        get(&store, "minecraft:bamboo_block", old_scope).status,
        Status::NotFound
    );

    let pack_scope = Scope {
        packs: vec!["minecraft:update_1_20".into()],
        ..Scope::new("1.19.4")
    };
    let overridden = get(&store, "minecraft:netherite_sword_smithing", pack_scope);
    assert_eq!(overridden.recipes.len(), 1);
    let recipe = &overridden.recipes[0];
    assert_eq!(recipe.serializer, "minecraft:smithing_transform");
    assert_eq!(recipe.feature.as_deref(), Some("minecraft:update_1_20"));
    assert!(
        recipe
            .ingredients
            .iter()
            .any(|ingredient| ingredient.role == "template")
    );

    for version in ["", "99.99"] {
        assert!(
            store
                .get_recipe(&GetRequest {
                    scope: Scope::new(version),
                    id: "minecraft:crafting_table".into(),
                })
                .is_err(),
            "accepted invalid or absent version {version:?}"
        );
    }
    assert!(
        serde_json::from_value::<GetRequest>(json!({ "id": "minecraft:crafting_table" })).is_err()
    );
    assert!(serde_json::from_value::<FindRequest>(json!({ "scope": {} })).is_err());
    assert!(serde_json::from_value::<SearchRequest>(json!({ "text": "工作台" })).is_err());
}
