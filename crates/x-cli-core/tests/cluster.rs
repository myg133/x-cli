//! 生成期聚类的回归测试
//!
//! 只验证「创建→回读」这一种可推断形状：
//! - 正向：petstore 的 `POST /pets` + `GET /pets/{petId}` 应产出候选
//! - 反向：参数不叫 id（`/pets/{name}`）不应产出候选
//! - 已手写覆盖的组合不重复产出
//! - 草稿本身必须能通过 `parse_workflow_str` + `validate_with_spec`

use x_cli_core::{
    cluster_create_then_read, parse_openapi_str, parse_workflow_str, validate_with_spec, Workflow,
};

const PETSTORE: &str = include_str!("fixtures/petstore.yaml");

/// 反向用例：GET 用 `name` 而不是 id 作路径参数
const NAME_PARAM_SPEC: &str = r#"
openapi: 3.0.0
info:
  title: name-param
  version: "1"
paths:
  /pets:
    post:
      operationId: createPet
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/Pet'
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Pet'
  /pets/{name}:
    get:
      operationId: getPetByName
      parameters:
        - name: name
          in: path
          required: true
          schema:
            type: string
      responses:
        "200":
          description: ok
components:
  schemas:
    Pet:
      type: object
      properties:
        id:
          type: string
        name:
          type: string
"#;

#[test]
fn petstore_yields_create_then_read_candidate() {
    let spec = parse_openapi_str(PETSTORE).expect("parse petstore");

    let candidates = cluster_create_then_read(&spec, &[], 20);
    let pets = candidates
        .iter()
        .find(|c| c.workflow.name == "pets_create_and_read")
        .unwrap_or_else(|| {
            panic!(
                "应产出 pets_create_and_read，实际: {:?}",
                candidates
                    .iter()
                    .map(|c| &c.workflow.name)
                    .collect::<Vec<_>>()
            )
        });

    assert_eq!(pets.workflow.steps.len(), 2);
    assert_eq!(
        pets.workflow.steps[0].endpoint.as_deref(),
        Some("pet__post__pets")
    );
    assert_eq!(
        pets.workflow.steps[1].endpoint.as_deref(),
        Some("pet__get__pets_petId")
    );
    // 读步骤用创建返回的 id 填路径参数
    assert_eq!(
        pets.workflow.steps[1].inputs.path_params.get("petId"),
        Some(&"$steps.create.response.body.id".to_string())
    );
    assert_eq!(
        pets.workflow.steps[1].depends_on,
        vec!["create".to_string()]
    );
    // 主键不应作为创建步骤的外部输入
    assert!(
        !pets.workflow.inputs.iter().any(|i| i.name == "id"),
        "主键不应成为 workflow 输入: {:?}",
        pets.workflow
            .inputs
            .iter()
            .map(|i| &i.name)
            .collect::<Vec<_>>()
    );
    // 草稿必须自身合法，否则人工移进 workflows/ 会让 serve 起不来
    validate_with_spec(&pets.workflow, &spec).expect("候选必须通过校验");
    let yaml = serde_yaml::to_string(&pets.workflow).expect("序列化");
    parse_workflow_str(&yaml).expect("候选 yaml 必须能重新解析");
}

#[test]
fn non_id_path_param_yields_no_candidate() {
    let spec = parse_openapi_str(NAME_PARAM_SPEC).expect("parse spec");
    let candidates = cluster_create_then_read(&spec, &[], 20);
    assert!(
        candidates.is_empty(),
        "路径参数是 name 而不是 id，不应产出候选: {:?}",
        candidates
            .iter()
            .map(|c| &c.workflow.name)
            .collect::<Vec<_>>()
    );
}

#[test]
fn existing_workflow_suppresses_duplicate_candidate() {
    let spec = parse_openapi_str(PETSTORE).expect("parse petstore");

    let hand_written: Workflow = parse_workflow_str(
        r#"
name: 手写的创建并回读
steps:
  - name: create
    endpoint: pet__post__pets
  - name: read
    endpoint: pet__get__pets_petId
    inputs:
      path_params:
        petId: "$steps.create.response.body.id"
"#,
    )
    .expect("parse workflow");

    let candidates = cluster_create_then_read(&spec, &[hand_written], 20);
    assert!(
        !candidates
            .iter()
            .any(|c| c.workflow.name == "pets_create_and_read"),
        "已被手写 workflow 覆盖的组合不应重复产出"
    );
}

#[test]
fn max_limits_candidate_count() {
    let spec = parse_openapi_str(PETSTORE).expect("parse petstore");
    let candidates = cluster_create_then_read(&spec, &[], 1);
    assert_eq!(candidates.len(), 1, "上限应生效");
}
